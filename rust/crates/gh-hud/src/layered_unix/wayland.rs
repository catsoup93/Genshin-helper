//! Wayland layer-shell internals for the Linux overlay host.

use super::{
    HTCAPTION, HostCommand, HostShared, LayeredWindowConfig, apply_direct_drag_resize,
    compute_resize_hit_test, current_game_display_info,
};
use calloop::channel::{Channel, Event as ChannelEvent};
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, LoopHandle, LoopSignal, RegistrationToken};
use gh_core::frame::RectI32;
use gh_core::platform::{OverlayHandler, OverlayMessage, OverlaySurface};
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState, Region};
use smithay_client_toolkit::globals::GlobalData;
use smithay_client_toolkit::output::{OutputHandler, OutputInfo, OutputState};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::reexports::client::globals::registry_queue_init;
use smithay_client_toolkit::reexports::client::protocol::{
    wl_output, wl_pointer, wl_seat, wl_shm, wl_surface,
};
use smithay_client_toolkit::reexports::client::{Connection, Dispatch, QueueHandle};
use smithay_client_toolkit::reexports::protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
};
use smithay_client_toolkit::reexports::protocols::wp::viewporter::client::{
    wp_viewport, wp_viewporter,
};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::{delegate_registry, registry_handlers};
use smithay_client_toolkit::seat::pointer::{BTN_LEFT, PointerEvent, PointerEventKind, PointerHandler};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::WaylandSurface as SctkWaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
    Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
    LayerSurfaceConfigure,
};
use smithay_client_toolkit::shm::Shm;
use smithay_client_toolkit::shm::ShmHandler;
use smithay_client_toolkit::shm::slot::{Buffer as ShmBuffer, SlotPool};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

const FLUSH_TIMER_ID: usize = usize::MAX - 1;
const PLACEMENT_TIMER_ID: usize = usize::MAX - 2;
const FLUSH_RETRY_MS: u32 = 8;
const PLACEMENT_CHECK_MS: u32 = 250;
const MAX_BUFFERS: usize = 3;
static CANVAS_SIZE_WARNING: Once = Once::new();

pub(super) fn run_wayland(
    config: LayeredWindowConfig,
    handler: Box<dyn OverlayHandler>,
    shared: Arc<HostShared>,
    receiver: Channel<HostCommand>,
    ready_tx: std::sync::mpsc::SyncSender<Result<(), String>>,
) -> Result<(), String> {
    let connection = Connection::connect_to_env()
        .map_err(|err| format!("Wayland connection unavailable: {err}"))?;
    let (globals, mut event_queue) = registry_queue_init(&connection)
        .map_err(|err| format!("Wayland registry unavailable: {err}"))?;
    let qh = event_queue.handle();
    let mut event_loop: EventLoop<OverlayLoop> =
        EventLoop::try_new().map_err(|err| format!("calloop init: {err}"))?;
    let loop_handle = event_loop.handle();
    let loop_signal = event_loop.get_signal();

    let compositor = CompositorState::bind::<OverlayLoop>(&globals, &qh)
        .map_err(|err| format!("wl_compositor unavailable: {err}"))?;
    let shm = Shm::bind::<OverlayLoop>(&globals, &qh)
        .map_err(|err| format!("wl_shm unavailable: {err}"))?;
    let layer_shell = LayerShell::bind::<OverlayLoop>(&globals, &qh)
        .map_err(|err| format!("wlr-layer-shell unavailable: {err}"))?;
    let output_state = OutputState::new::<OverlayLoop>(&globals, &qh);
    let seat_state = SeatState::new::<OverlayLoop>(&globals, &qh);
    let fractional_manager = globals
        .bind::<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, _, _>(
            &qh,
            1..=1,
            GlobalData,
        )
        .ok();
    let viewporter = globals
        .bind::<wp_viewporter::WpViewporter, _, _>(&qh, 1..=1, GlobalData)
        .ok();

    let mut data = OverlayLoop {
        registry_state: RegistryState::new(&globals),
        output_state,
        seat_state,
        shm: Some(shm),
        surface: None,
        handler,
        shared: Arc::clone(&shared),
        loop_signal,
        pointers: Vec::new(),
        pointer_pos: (0.0, 0.0),
        drag: None,
        destroyed: false,
        last_game_generation: super::game_display_generation(),
    };

    // Populate output/seat metadata before creating the layer surface so an
    // explicit output name and the game monitor can be matched by name/rect.
    event_queue
        .roundtrip(&mut data)
        .map_err(|err| format!("Wayland roundtrip: {err}"))?;

    let display = current_game_display_info();
    let output = choose_output(&data.output_state, &config, display.as_ref());
    let output_info = output
        .as_ref()
        .and_then(|output| data.output_state.info(output));

    tracing::debug!(
        target: "gh_hud::overlay",
        output = ?output_info.as_ref().map(|info| info.name.clone()),
        logical_position = ?output_info.as_ref().and_then(|info| info.logical_position),
        logical_size = ?output_info.as_ref().and_then(|info| info.logical_size),
        scale = output_info.as_ref().map(|info| info.scale_factor),
        "[Overlay] selected output"
    );

    let wl_surface = compositor.create_surface(&qh);
    let layer_surface = layer_shell.create_layer_surface(
        &qh,
        wl_surface.clone(),
        Layer::Overlay,
        Some("genshin-helper"),
        output.as_ref(),
    );
    layer_surface.set_layer(Layer::Overlay);
    layer_surface.set_anchor(Anchor::TOP | Anchor::LEFT);
    layer_surface.set_exclusive_zone(-1);
    layer_surface.set_keyboard_interactivity(KeyboardInteractivity::None);
    layer_surface.set_size(1, 1);
    layer_surface.set_margin(0, 0, 0, 0);
    layer_surface.commit();

    let empty_region = Region::new(&compositor)
        .map_err(|err| format!("wl_region unavailable: {err}"))?;
    layer_surface.set_input_region(Some(empty_region.wl_region()));
    layer_surface.commit();

    let fractional = fractional_manager
        .as_ref()
        .map(|manager| manager.get_fractional_scale(&wl_surface, &qh, ()));
    let viewport = viewporter
        .as_ref()
        .map(|viewporter| viewporter.get_viewport(&wl_surface, &qh, ()));

    let shm = data.shm.take().ok_or_else(|| "wl_shm state missing".to_owned())?;
    let initial_scale = output_info
        .as_ref()
        .map(|info| info.scale_factor.max(1) as f64)
        .unwrap_or(1.0);
    let surface = WaylandSurface {
        config: config.clone(),
        shared: Arc::clone(&shared),
        wl_surface,
        layer_surface,
        compositor,
        shm,
        output,
        output_info,
        fractional,
        viewport,
        scale: initial_scale,
        fractional_scale: None,
        placement: None,
        pool: None,
        pool_geometry: None,
        buffers: Vec::new(),
        last_frame: None,
        pending: None,
        configured: false,
        configure_requested: false,
        visible: false,
        dragging: false,
        edit_mode: false,
        timers: TimerRegistry::new(loop_handle.clone()),
    };
    if let Some(surface) = data.surface.as_ref() {
        surface.timers.set(
            PLACEMENT_TIMER_ID,
            Duration::from_millis(u64::from(PLACEMENT_CHECK_MS)),
        );
    }
    data.surface = Some(surface);

    WaylandSource::new(connection.clone(), event_queue)
        .insert(loop_handle.clone())
        .map_err(|err| format!("Wayland source insert: {err}"))?;
    loop_handle
        .insert_source(receiver, |event, _, data: &mut OverlayLoop| match event {
            ChannelEvent::Msg(command) => data.handle_command(command),
            ChannelEvent::Closed => data.stop(),
        })
        .map_err(|err| format!("overlay channel insert: {err}"))?;

    shared.running.store(true, Ordering::Release);
    let _ = ready_tx.send(Ok(()));
    event_loop
        .run(None, &mut data, |_| {})
        .map_err(|err| format!("calloop run: {err}"))?;
    shared.running.store(false, Ordering::Release);
    Ok(())
}

fn choose_output(
    outputs: &OutputState,
    config: &LayeredWindowConfig,
    display: Option<&gh_core::platform::GameDisplayInfo>,
) -> Option<wl_output::WlOutput> {
    let all: Vec<wl_output::WlOutput> = outputs.outputs().collect();
    if let Some(name) = config.output_name.as_deref() {
        for output in &all {
            if outputs
                .info(output)
                .and_then(|info| info.name)
                .as_deref()
                == Some(name)
            {
                return Some(output.clone());
            }
        }
    }
    if let Some(monitor) = display.and_then(|display| display.monitor_rect) {
        for output in &all {
            let Some(info) = outputs.info(output) else {
                continue;
            };
            let (x, y) = info.logical_position.unwrap_or((0, 0));
            let (width, height) = info.logical_size.unwrap_or((0, 0));
            if width <= 0 || height <= 0 {
                continue;
            }
            if monitor.x < x + width
                && monitor.x + monitor.width > x
                && monitor.y < y + height
                && monitor.y + monitor.height > y
            {
                return Some(output.clone());
            }
        }
    }
    all.into_iter().next()
}

struct OverlayLoop {
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    shm: Option<Shm>,
    surface: Option<WaylandSurface>,
    handler: Box<dyn OverlayHandler>,
    shared: Arc<HostShared>,
    loop_signal: LoopSignal,
    pointers: Vec<wl_pointer::WlPointer>,
    pointer_pos: (f64, f64),
    drag: Option<DragState>,
    destroyed: bool,
    last_game_generation: u64,
}

impl OverlayLoop {
    fn handle_command(&mut self, command: HostCommand) {
        match command {
            HostCommand::Message(message) => {
                if message == OverlayMessage::Close {
                    self.destroy();
                    return;
                }
                let mut handled = false;
                if let Some(surface) = self.surface.as_mut() {
                    handled = self.handler.on_app_message(surface, message);
                }
                if handled {
                    return;
                }
                match message {
                    OverlayMessage::Hide => {
                        if let Some(surface) = self.surface.as_mut() {
                            surface.hide();
                        }
                    }
                    OverlayMessage::Edit { enabled } => {
                        if let Some(surface) = self.surface.as_mut() {
                            surface.set_edit_mode(enabled);
                        }
                    }
                    OverlayMessage::Close => self.destroy(),
                    OverlayMessage::Show
                    | OverlayMessage::Update
                    | OverlayMessage::AssetReady => {}
                }
            }
            HostCommand::SetScreenOffset(offset) => {
                *self
                    .shared
                    .screen_offset
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = offset;
            }
            HostCommand::Close => self.destroy(),
        }
    }

    fn stop(&mut self) {
        self.loop_signal.stop();
    }

    fn destroy(&mut self) {
        if self.destroyed {
            return;
        }
        self.destroyed = true;
        if let Some(mut surface) = self.surface.take() {
            self.handler.on_destroy(&mut surface);
            surface.destroy();
        }
        self.loop_signal.stop();
    }

    fn timer_fired(&mut self, id: usize, generation: u64) {
        if id == PLACEMENT_TIMER_ID {
            let game_generation = super::game_display_generation();
            if game_generation != self.last_game_generation {
                self.last_game_generation = game_generation;
                if let Some(surface) = self.surface.as_mut() {
                    surface.reapply_last_frame();
                }
            }
            if let Some(surface) = self.surface.as_ref() {
                surface.timers.rearm(
                    PLACEMENT_TIMER_ID,
                    Duration::from_millis(u64::from(PLACEMENT_CHECK_MS)),
                    generation,
                );
            }
            return;
        }
        if id == FLUSH_TIMER_ID {
            let more = self
                .surface
                .as_mut()
                .is_some_and(WaylandSurface::flush_pending);
            if let Some(surface) = self.surface.as_mut() {
                if more {
                    surface.timers.rearm(
                        FLUSH_TIMER_ID,
                        Duration::from_millis(u64::from(FLUSH_RETRY_MS)),
                        generation,
                    );
                } else {
                    surface.timers.kill(FLUSH_TIMER_ID);
                }
            }
            return;
        }

        let interval = self
            .surface
            .as_ref()
            .and_then(|surface| surface.timers.interval_if(id, generation));
        let Some(interval) = interval else {
            return;
        };
        if let Some(surface) = self.surface.as_mut() {
            self.handler.on_timer(surface, id);
        }
        if let Some(surface) = self.surface.as_ref()
            && surface.timers.is_current(id, generation)
        {
            surface.timers.rearm(id, interval, generation);
        }
    }

    fn pointer_event(&mut self, event: &PointerEvent) {
        let Some(surface) = self.surface.as_mut() else {
            return;
        };
        if event.surface != surface.wl_surface {
            return;
        }
        match &event.kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.pointer_pos = event.position;
                self.update_drag();
            }
            PointerEventKind::Leave { .. } => {
                self.end_drag();
            }
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                if !surface.edit_mode || surface.pending.is_some() {
                    return;
                }
                let (pointer_x, pointer_y) = surface.pointer_physical(event.position);
                let physical = surface
                    .placement
                    .as_ref()
                    .map(|placement| placement.physical)
                    .unwrap_or(RectI32 {
                        x: 0,
                        y: 0,
                        width: surface.shared_size().0,
                        height: surface.shared_size().1,
                    });
                let hit = if surface.config.resizable {
                    compute_resize_hit_test(
                        pointer_x,
                        pointer_y,
                        physical,
                        surface.config.resize_border_px,
                    )
                } else {
                    HTCAPTION
                };
                let work_area = surface
                    .placement
                    .as_ref()
                    .map(|placement| placement.work_area)
                    .unwrap_or((0, 0, physical.width, physical.height));
                self.drag = Some(DragState {
                    hit,
                    start_cursor: (pointer_x, pointer_y),
                    start_rect: physical,
                    last_rect: physical,
                    work_area,
                });
                surface.dragging = true;
                self.handler.on_drag_start(surface);
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                self.end_drag();
            }
            PointerEventKind::Axis { vertical, .. } => {
                if !surface.edit_mode {
                    return;
                }
                let steps = if vertical.value120 != 0 {
                    vertical.value120 / 120
                } else {
                    vertical.discrete
                };
                let steps = steps.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
                self.handler.on_wheel(surface, steps, false);
            }
            _ => {}
        }
    }

    fn update_drag(&mut self) {
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        let Some(surface) = self.surface.as_mut() else {
            return;
        };
        let (pointer_x, pointer_y) = surface.pointer_physical(self.pointer_pos);
        let dx = pointer_x - drag.start_cursor.0;
        let dy = pointer_y - drag.start_cursor.1;
        let next = apply_direct_drag_resize(
            drag.hit,
            drag.start_rect,
            dx,
            dy,
            surface.config.min_size,
            surface.config.max_size,
            Some(drag.work_area),
        );
        if next == drag.last_rect {
            return;
        }
        drag.last_rect = next;
        surface.apply_physical_rect(next);
        if drag.hit == HTCAPTION {
            self.handler.on_moving(surface, next);
        } else {
            self.handler.on_sizing(surface, next);
        }
    }

    fn end_drag(&mut self) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        if let Some(surface) = self.surface.as_mut() {
            surface.dragging = false;
            self.handler.on_drag_end(surface, drag.last_rect);
        }
    }
}

impl ProvidesRegistryState for OverlayLoop {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    registry_handlers![OutputState, SeatState];
}

delegate_registry!(OverlayLoop);
smithay_client_toolkit::delegate_dispatch2!(OverlayLoop);

impl OutputHandler for OverlayLoop {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        self.refresh_output(&output);
    }

    fn update_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        self.refresh_output(&output);
    }

    fn output_destroyed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        if let Some(surface) = self.surface.as_mut()
            && surface.output.as_ref() == Some(&output)
        {
            surface.output_info = None;
        }
    }
}

impl OverlayLoop {
    fn refresh_output(&mut self, output: &wl_output::WlOutput) {
        let Some(surface) = self.surface.as_mut() else {
            return;
        };
        if surface.output.as_ref() != Some(output) {
            return;
        }
        if let Some(info) = self.output_state.info(output) {
            surface.set_output_info(info);
        }
    }
}

impl SeatHandler for OverlayLoop {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _seat: wl_seat::WlSeat,
    ) {
    }

    fn remove_seat(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _seat: wl_seat::WlSeat,
    ) {
    }

    fn new_capability(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer
            && let Ok(pointer) = self.seat_state.get_pointer(qh, &seat)
        {
            self.pointers.push(pointer);
        }
    }

    fn remove_capability(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer {
            self.pointers.clear();
        }
    }
}

impl PointerHandler for OverlayLoop {
    fn pointer_frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            self.pointer_event(event);
        }
    }
}

impl CompositorHandler for OverlayLoop {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _new_factor: i32,
    ) {
        if let Some(state) = self.surface.as_mut()
            && state.wl_surface == *surface
            && let Some(output) = state.output.as_ref()
            && let Some(info) = self.output_state.info(output)
        {
            state.set_output_info(info);
        }
    }

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        output: &wl_output::WlOutput,
    ) {
        if let Some(state) = self.surface.as_mut()
            && state.wl_surface == *surface
            && let Some(info) = self.output_state.info(output)
        {
            state.output = Some(output.clone());
            state.set_output_info(info);
        }
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }
}

impl ShmHandler for OverlayLoop {
    fn shm_state(&mut self) -> &mut Shm {
        if let Some(surface) = self.surface.as_mut() {
            &mut surface.shm
        } else {
            self.shm.as_mut().expect("wl_shm state present")
        }
    }
}

impl LayerShellHandler for OverlayLoop {
    fn closed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        layer: &LayerSurface,
    ) {
        if self
            .surface
            .as_ref()
            .is_some_and(|surface| surface.layer_surface == *layer)
        {
            self.destroy();
        }
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        if let Some(surface) = self.surface.as_mut()
            && surface.layer_surface == *layer
        {
            surface.configured = true;
            surface.configure_requested = false;
            if let Some(output) = surface.output.as_ref()
                && let Some(info) = self.output_state.info(output)
            {
                surface.set_output_info(info);
            }
            if surface.pending.is_none()
                && let Some(last) = surface.last_frame.clone()
            {
                surface.pending = Some(last);
            }
            surface.flush_pending();
            if surface.pending.is_some() {
                surface.timers.set(
                    FLUSH_TIMER_ID,
                    Duration::from_millis(u64::from(FLUSH_RETRY_MS)),
                );
            }
            let _ = configure;
        }
    }
}

impl Dispatch<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, GlobalData>
    for OverlayLoop
{
    fn event(
        _state: &mut OverlayLoop,
        _proxy: &wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
        _event: wp_fractional_scale_manager_v1::Event,
        _data: &GlobalData,
        _conn: &Connection,
        _qh: &QueueHandle<OverlayLoop>,
    ) {
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for OverlayLoop {
    fn event(
        state: &mut OverlayLoop,
        _proxy: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<OverlayLoop>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
            && let Some(surface) = state.surface.as_mut()
        {
            surface.fractional_scale = Some(f64::from(scale) / 120.0);
            surface.reapply_last_frame();
        }
    }
}

impl Dispatch<wp_viewporter::WpViewporter, GlobalData> for OverlayLoop {
    fn event(
        _state: &mut OverlayLoop,
        _proxy: &wp_viewporter::WpViewporter,
        _event: wp_viewporter::Event,
        _data: &GlobalData,
        _conn: &Connection,
        _qh: &QueueHandle<OverlayLoop>,
    ) {
    }
}

impl Dispatch<wp_viewport::WpViewport, ()> for OverlayLoop {
    fn event(
        _state: &mut OverlayLoop,
        _proxy: &wp_viewport::WpViewport,
        _event: wp_viewport::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<OverlayLoop>,
    ) {
    }
}

struct TimerRegistry {
    handle: LoopHandle<'static, OverlayLoop>,
    entries: Mutex<HashMap<usize, TimerEntry>>,
    tokens: Mutex<HashMap<usize, RegistrationToken>>,
    next_generation: AtomicU64,
}

#[derive(Clone, Copy)]
struct TimerEntry {
    interval: Duration,
    generation: u64,
}

impl TimerRegistry {
    fn new(handle: LoopHandle<'static, OverlayLoop>) -> Self {
        Self {
            handle,
            entries: Mutex::new(HashMap::new()),
            tokens: Mutex::new(HashMap::new()),
            next_generation: AtomicU64::new(1),
        }
    }

    fn set(&self, id: usize, interval: Duration) {
        let generation = self.next_generation.fetch_add(1, Ordering::Relaxed);
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id, TimerEntry { interval, generation });
        self.remove_token(id);
        self.rearm(id, interval, generation);
    }

    fn kill(&self, id: usize) {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&id);
        self.remove_token(id);
    }

    fn interval_if(&self, id: usize, generation: u64) -> Option<Duration> {
        self.entries
            .lock()
            .ok()
            .and_then(|entries| entries.get(&id).copied())
            .filter(|entry| entry.generation == generation)
            .map(|entry| entry.interval)
    }

    fn is_current(&self, id: usize, generation: u64) -> bool {
        self.entries
            .lock()
            .ok()
            .and_then(|entries| entries.get(&id).copied())
            .is_some_and(|entry| entry.generation == generation)
    }

    fn rearm(&self, id: usize, interval: Duration, generation: u64) {
        self.remove_token(id);
        let handle = self.handle.clone();
        let token = handle
            .insert_source(
                Timer::from_duration(interval.max(Duration::from_millis(1))),
                move |_, _, data: &mut OverlayLoop| {
                    data.timer_fired(id, generation);
                    TimeoutAction::Drop
                },
            )
            .ok();
        if let Some(token) = token {
            self.tokens
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(id, token);
        }
    }

    fn remove_token(&self, id: usize) {
        let token = self
            .tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&id);
        if let Some(token) = token {
            self.handle.remove(token);
        }
    }
}

#[derive(Clone)]
struct FramePayload {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    premultiplied: bool,
    rgba: Vec<u8>,
    global_alpha: u8,
    keep_position: bool,
}

enum PresentOutcome {
    Presented,
    Retry,
    Skipped,
}

struct Placement {
    physical: RectI32,
    logical: RectI32,
    scale: f64,
    origin_phys: (i32, i32),
    work_area: (i32, i32, i32, i32),
    window_dx: i32,
    window_dy: i32,
}

/// Pixel geometry for one frame and its shm buffer. The stride and byte length
/// are always derived from the same width/height pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BufferGeometry {
    width: i32,
    height: i32,
    stride: i32,
    byte_len: usize,
}

impl BufferGeometry {
    fn new(width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        let stride = width.checked_mul(4)?;
        let byte_len = usize::try_from(stride)
            .ok()?
            .checked_mul(usize::try_from(height).ok()?)?;
        Some(Self {
            width,
            height,
            stride,
            byte_len,
        })
    }

    fn pool_matches(self, current: Option<Self>) -> bool {
        current == Some(self)
    }
}

struct DragState {
    hit: u32,
    start_cursor: (i32, i32),
    start_rect: RectI32,
    last_rect: RectI32,
    work_area: (i32, i32, i32, i32),
}

struct WaylandSurface {
    config: LayeredWindowConfig,
    shared: Arc<HostShared>,
    wl_surface: wl_surface::WlSurface,
    layer_surface: LayerSurface,
    compositor: CompositorState,
    shm: Shm,
    output: Option<wl_output::WlOutput>,
    output_info: Option<OutputInfo>,
    fractional: Option<wp_fractional_scale_v1::WpFractionalScaleV1>,
    viewport: Option<wp_viewport::WpViewport>,
    scale: f64,
    fractional_scale: Option<f64>,
    placement: Option<Placement>,
    pool: Option<SlotPool>,
    pool_geometry: Option<BufferGeometry>,
    buffers: Vec<ShmBuffer>,
    last_frame: Option<FramePayload>,
    pending: Option<FramePayload>,
    configured: bool,
    configure_requested: bool,
    visible: bool,
    dragging: bool,
    edit_mode: bool,
    timers: TimerRegistry,
}

impl WaylandSurface {
    fn shared_size(&self) -> (i32, i32) {
        *self
            .shared
            .surface_size
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn set_output_info(&mut self, info: OutputInfo) {
        let old_scale = self.scale;
        self.output_info = Some(info.clone());
        self.scale = self
            .fractional_scale
            .unwrap_or_else(|| info.scale_factor.max(1) as f64);
        if (old_scale - self.scale).abs() > f64::EPSILON {
            self.reapply_last_frame();
        }
    }

    fn effective_scale(&self) -> f64 {
        self.fractional_scale.unwrap_or(self.scale).max(0.1)
    }

    fn pointer_physical(&self, local: (f64, f64)) -> (i32, i32) {
        let Some(placement) = self.placement.as_ref() else {
            return (local.0.round() as i32, local.1.round() as i32);
        };
        (
            placement.origin_phys.0
                + (((placement.logical.x - placement.window_dx) as f64 + local.0)
                    * placement.scale)
                    .round() as i32,
            placement.origin_phys.1
                + (((placement.logical.y - placement.window_dy) as f64 + local.1)
                    * placement.scale)
                    .round() as i32,
        )
    }

    fn apply_physical_rect(&mut self, rect: RectI32) {
        self.place_frame(rect.x, rect.y, rect.width, rect.height, false);
        if self.edit_mode {
            self.set_edit_mode(true);
        } else {
            self.wl_surface.commit();
        }
    }

    fn place_frame(&mut self, x: i32, y: i32, width: i32, height: i32, keep_position: bool) {
        if width <= 0 || height <= 0 {
            return;
        }
        let offset = self.shared.screen_offset();
        let display = current_game_display_info();
        let game_origin = display
            .map(|display| (display.game_rect.x, display.game_rect.y))
            .unwrap_or((0, 0));
        let (window_dx, window_dy) = display
            .and_then(|display| {
                display
                    .monitor_rect
                    .zip(display.window_rect_logical)
            })
            .map(|(monitor, window)| (window.x - monitor.x, window.y - monitor.y))
            .unwrap_or((0, 0));
        let mut physical = RectI32 {
            x: x.saturating_add(offset.0).saturating_sub(game_origin.0),
            y: y.saturating_add(offset.1).saturating_sub(game_origin.1),
            width,
            height,
        };
        let scale = self.effective_scale();
        let (out_w, out_h) = self
            .output_info
            .as_ref()
            .and_then(|info| info.logical_size)
            .unwrap_or((width, height));
        let logical_w = ((width as f64) / scale).round().max(1.0) as i32;
        let logical_h = ((height as f64) / scale).round().max(1.0) as i32;
        let mut local_x =
            window_dx + ((physical.x as f64) / scale).round() as i32;
        let mut local_y =
            window_dy + ((physical.y as f64) / scale).round() as i32;
        local_x = local_x.clamp(0, (out_w - logical_w).max(0));
        local_y = local_y.clamp(0, (out_h - logical_h).max(0));
        physical.x =
            ((local_x - window_dx) as f64 * scale).round() as i32;
        physical.y =
            ((local_y - window_dy) as f64 * scale).round() as i32;

        if keep_position
            && let Some(previous) = self.placement.as_ref()
        {
            physical = previous.physical;
        }

        let origin_phys = (0, 0);
        let work_area = (
            0,
            0,
            (out_w as f64 * scale).round() as i32,
            (out_h as f64 * scale).round() as i32,
        );
        let logical = RectI32 {
            x: local_x,
            y: local_y,
            width: logical_w,
            height: logical_h,
        };

        tracing::debug!(
            target: "gh_hud::overlay",
            x,
            y,
            width,
            height,
            physical = ?physical,
            logical = ?logical,
            scale,
            out_w,
            out_h,
            "[Overlay] place frame"
        );
        self.layer_surface.set_size(logical_w as u32, logical_h as u32);
        self.layer_surface
            .set_margin(local_y, 0, 0, local_x);
        if let Some(viewport) = self.viewport.as_ref() {
            self.wl_surface.set_buffer_scale(1);
            viewport.set_destination(logical_w, logical_h);
        } else {
            self.wl_surface.set_buffer_scale(scale.round().max(1.0) as i32);
        }
        self.placement = Some(Placement {
            physical,
            logical,
            scale,
            origin_phys,
            work_area,
            window_dx,
            window_dy,
        });
    }

    fn ensure_pool(&mut self, geometry: BufferGeometry) -> Result<(), String> {
        // Pool capacity must follow the frame's own geometry. Placement can be
        // changed by drag/resize (and keep_position can reuse an older physical
        // rect), so it is not a valid proxy for buffer size.
        if self.pool.is_some() && geometry.pool_matches(self.pool_geometry) {
            return Ok(());
        }
        let pool = SlotPool::new(geometry.byte_len.max(4), &self.shm)
            .map_err(|err| format!("shm pool: {err}"))?;
        self.pool = Some(pool);
        self.pool_geometry = Some(geometry);
        self.buffers.clear();
        self.shared.realloc_count.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }

    fn flush_pending(&mut self) -> bool {
        if !self.configured {
            return false;
        }
        let Some(payload) = self.pending.take() else {
            return false;
        };
        match self.present_payload(&payload) {
            Ok(PresentOutcome::Presented | PresentOutcome::Skipped) => false,
            Ok(PresentOutcome::Retry) => {
                self.pending = Some(payload);
                true
            }
            Err(err) => {
                tracing::debug!(target: "gh_hud::overlay", "[Overlay] present failed: {err}");
                false
            }
        }
    }

    fn present_payload(&mut self, payload: &FramePayload) -> Result<PresentOutcome, String> {
        let Some(geometry) = BufferGeometry::new(payload.width, payload.height) else {
            return Err("empty frame".to_owned());
        };
        self.place_frame(
            payload.x,
            payload.y,
            payload.width,
            payload.height,
            payload.keep_position,
        );
        if payload.rgba.len() != geometry.byte_len {
            return Err("RGBA length does not match frame size".to_owned());
        }
        self.ensure_pool(geometry)?;
        let argb = to_argb8888(
            &payload.rgba,
            payload.premultiplied,
            payload.global_alpha,
        );
        if argb.len() != geometry.byte_len {
            return Err("converted frame length does not match frame size".to_owned());
        }

        let mut chosen = None;
        if let Some(pool) = self.pool.as_mut() {
            for (index, buffer) in self.buffers.iter().enumerate() {
                if !buffer.slot().has_active_buffers() {
                    chosen = Some(index);
                    break;
                }
            }
            if chosen.is_none() && self.buffers.len() < MAX_BUFFERS {
                let (buffer, canvas) = pool
                    .create_buffer(
                        geometry.width,
                        geometry.height,
                        geometry.stride,
                        wl_shm::Format::Argb8888,
                    )
                    .map_err(|err| format!("shm buffer: {err}"))?;
                if !copy_frame_to_canvas(canvas, &argb, geometry) {
                    return Ok(PresentOutcome::Skipped);
                }
                self.buffers.push(buffer);
                chosen = Some(self.buffers.len() - 1);
            }
            if let Some(index) = chosen {
                if self.buffers[index].slot().has_active_buffers() {
                    return Ok(PresentOutcome::Retry);
                }
                if let Some(canvas) = self.buffers[index].canvas(pool) {
                    if !copy_frame_to_canvas(canvas, &argb, geometry) {
                        return Ok(PresentOutcome::Skipped);
                    }
                } else {
                    return Ok(PresentOutcome::Retry);
                }
            }
        }
        let Some(index) = chosen else {
            return Ok(PresentOutcome::Retry);
        };

        self.buffers[index]
            .attach_to(&self.wl_surface)
            .map_err(|err| format!("buffer attach: {err}"))?;
        self.wl_surface
            .damage_buffer(0, 0, payload.width, payload.height);
        self.wl_surface.commit();
        self.visible = true;
        self.shared.visible.store(true, Ordering::Release);
        self.shared
            .set_surface_size((payload.width, payload.height));
        self.last_frame = Some(payload.clone());
        Ok(PresentOutcome::Presented)
    }

    fn reapply_last_frame(&mut self) {
        if let Some(frame) = self.last_frame.clone() {
            self.pending = Some(frame);
            let _ = self.flush_pending();
            if self.pending.is_some() {
                self.timers.set(
                    FLUSH_TIMER_ID,
                    Duration::from_millis(u64::from(FLUSH_RETRY_MS)),
                );
            }
        }
    }

    fn hide(&mut self) {
        self.wl_surface.attach(None, 0, 0);
        self.wl_surface.commit();
        // Attaching a null buffer unmaps a layer surface and returns it to the
        // unconfigured state. A later show must commit without a buffer and
        // wait for a fresh configure before attaching the next frame.
        self.configured = false;
        self.configure_requested = false;
        self.visible = false;
        self.shared.visible.store(false, Ordering::Release);
    }

    fn hide_and_release_surface(&mut self) {
        self.hide();
        self.pool = None;
        self.pool_geometry = None;
        self.buffers.clear();
        self.pending = None;
        self.last_frame = None;
        self.shared.set_surface_size((0, 0));
    }

    fn set_edit_mode(&mut self, enabled: bool) {
        self.edit_mode = enabled;
        self.shared.edit_mode.store(enabled, Ordering::Release);
        self.shared
            .click_through
            .store(!enabled, Ordering::Release);
        let region = Region::new(&self.compositor).ok();
        if let Some(region) = region {
            if enabled {
                let (width, height) = self
                    .placement
                    .as_ref()
                    .map(|placement| (placement.logical.width, placement.logical.height))
                    .unwrap_or((1, 1));
                region.add(0, 0, width.max(1), height.max(1));
            }
            self.wl_surface.set_input_region(Some(region.wl_region()));
            self.wl_surface.commit();
        }
        if !enabled {
            self.dragging = false;
        }
    }

    fn destroy(&mut self) {
        self.pool = None;
        self.pool_geometry = None;
        self.buffers.clear();
        if let Some(fractional) = self.fractional.take() {
            fractional.destroy();
        }
        if let Some(viewport) = self.viewport.take() {
            viewport.destroy();
        }
        self.visible = false;
        self.shared.visible.store(false, Ordering::Release);
        self.shared.running.store(false, Ordering::Release);
    }
}

impl OverlaySurface for WaylandSurface {
    fn window_id(&self) -> isize {
        self.shared.window_id
    }

    fn is_visible(&self) -> bool {
        self.visible
    }

    fn is_dragging(&self) -> bool {
        self.dragging
    }

    fn is_edit_mode(&self) -> bool {
        self.edit_mode
    }

    fn is_click_through(&self) -> bool {
        !self.edit_mode
    }

    fn surface_size(&self) -> (i32, i32) {
        self.shared_size()
    }

    fn surface_realloc_count(&self) -> usize {
        self.shared.realloc_count.load(Ordering::Acquire)
    }

    fn screen_offset(&self) -> (i32, i32) {
        self.shared.screen_offset()
    }

    fn set_edit_mode(&mut self, enabled: bool) {
        WaylandSurface::set_edit_mode(self, enabled);
    }

    fn present_premultiplied_rgba(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        pm_rgba: &[u8],
        global_alpha: u8,
        keep_position: bool,
    ) -> Result<(), String> {
        self.queue_frame(FramePayload {
            x,
            y,
            width: w,
            height: h,
            premultiplied: true,
            rgba: pm_rgba.to_vec(),
            global_alpha,
            keep_position,
        })
    }

    fn present_straight_rgba(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        rgba: &[u8],
        global_alpha: u8,
        keep_position: bool,
    ) -> Result<(), String> {
        self.queue_frame(FramePayload {
            x,
            y,
            width: w,
            height: h,
            premultiplied: false,
            rgba: rgba.to_vec(),
            global_alpha,
            keep_position,
        })
    }

    fn present_alpha(&mut self, global_alpha: u8) -> bool {
        if let Some(pending) = self.pending.as_mut() {
            pending.global_alpha = global_alpha;
            return true;
        }
        let Some(mut frame) = self.last_frame.clone() else {
            return false;
        };
        frame.global_alpha = global_alpha;
        if !self.visible {
            return false;
        }
        self.pending = Some(frame);
        let _ = self.flush_pending();
        if self.pending.is_some() {
            self.timers.set(
                FLUSH_TIMER_ID,
                Duration::from_millis(u64::from(FLUSH_RETRY_MS)),
            );
        }
        true
    }

    fn present_position(&mut self, x: i32, y: i32, _global_alpha: u8) -> bool {
        if !self.visible {
            return false;
        }
        let Some(frame) = self.last_frame.as_ref() else {
            return false;
        };
        let (width, height) = (frame.width, frame.height);
        self.place_frame(x, y, width, height, false);
        self.wl_surface.commit();
        true
    }

    fn hide(&mut self) {
        WaylandSurface::hide(self);
    }

    fn hide_and_release_surface(&mut self) {
        WaylandSurface::hide_and_release_surface(self);
    }

    fn set_timer(&self, id: usize, interval_ms: u32) {
        self.timers.set(
            id,
            Duration::from_millis(u64::from(interval_ms.max(1))),
        );
    }

    fn kill_timer(&self, id: usize) {
        self.timers.kill(id);
    }

    fn destroy_window(&mut self) {
        WaylandSurface::destroy(self);
    }
}

impl WaylandSurface {
    fn queue_frame(&mut self, frame: FramePayload) -> Result<(), String> {
        if frame.width <= 0 || frame.height <= 0 {
            return Err("invalid frame size".to_owned());
        }
        self.pending = Some(frame);
        if !self.configured {
            if !self.configure_requested {
                // After hide/unmap, request a new configure with a bufferless
                // commit. Attaching now would abort the Wayland connection.
                self.wl_surface.commit();
                self.configure_requested = true;
            }
            return Ok(());
        }
        let more = self.flush_pending();
        if more {
            self.timers.set(
                FLUSH_TIMER_ID,
                Duration::from_millis(u64::from(FLUSH_RETRY_MS)),
            );
        }
        Ok(())
    }
}

fn copy_frame_to_canvas(canvas: &mut [u8], argb: &[u8], geometry: BufferGeometry) -> bool {
    let Some(dst) = canvas.get_mut(..argb.len()) else {
        CANVAS_SIZE_WARNING.call_once(|| {
            tracing::warn!(
                target: "gh_hud::overlay",
                canvas_bytes = canvas.len(),
                frame_bytes = argb.len(),
                width = geometry.width,
                height = geometry.height,
                "[Overlay] shm canvas size mismatch; skipping frame"
            );
        });
        return false;
    };
    dst.copy_from_slice(argb);
    true
}

fn to_argb8888(rgba: &[u8], premultiplied: bool, global_alpha: u8) -> Vec<u8> {
    let ga = u32::from(global_alpha);
    let mut out = Vec::with_capacity(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        let alpha = ((px[3] as u32) * ga / 255) as u8;
        let a = u32::from(alpha);
        let (r, g, b) = if premultiplied {
            (
                ((px[0] as u32) * ga / 255) as u8,
                ((px[1] as u32) * ga / 255) as u8,
                ((px[2] as u32) * ga / 255) as u8,
            )
        } else {
            (
                (((px[0] as u32) * a + 127) / 255) as u8,
                (((px[1] as u32) * a + 127) / 255) as u8,
                (((px[2] as u32) * a + 127) / 255) as u8,
            )
        };
        out.extend_from_slice(&[b.min(alpha), g.min(alpha), r.min(alpha), alpha]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // Reproduces the nav mini HUD crash: the canvas was 421x99 (166716 bytes)
    // while the next frame was 580x150 (348000 bytes). The pool must follow
    // frame geometry, not the placement rect changed by resize/drag.
    #[test]
    fn nav_hud_resize_requires_new_pool_geometry() {
        let old = BufferGeometry::new(421, 99).expect("old geometry");
        let new = BufferGeometry::new(580, 150).expect("new geometry");

        assert_eq!(old.stride, 421 * 4);
        assert_eq!(old.byte_len, 166716);
        assert_eq!(new.stride, 580 * 4);
        assert_eq!(new.byte_len, 348000);
        assert_eq!(new.byte_len, new.stride as usize * new.height as usize);

        assert!(!new.pool_matches(Some(old)));
        assert!(new.pool_matches(Some(new)));
        assert!(!new.pool_matches(None));
    }

    #[test]
    fn checked_canvas_copy_skips_mismatched_frame_without_panic() {
        let old = BufferGeometry::new(421, 99).expect("old geometry");
        let new = BufferGeometry::new(580, 150).expect("new geometry");
        let mut canvas = vec![0xAA; old.byte_len];
        let frame = vec![0x55; new.byte_len];

        assert!(!copy_frame_to_canvas(&mut canvas, &frame, new));
        assert!(canvas.iter().all(|byte| *byte == 0xAA));
    }
}
