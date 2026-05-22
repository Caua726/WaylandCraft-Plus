use crate::bridge::BridgeState;
use crate::ddm::WLCDataState;
use crate::egl::EGLHelper;
use crate::output::WLCOutput;
use crate::seat::WLCSeatState;
use crate::xdg_spec::XDGSpecHelper;
use smithay::{
    backend::{allocator::dmabuf::Dmabuf, drm::DrmNode},
    delegate_compositor, delegate_dmabuf, delegate_presentation, delegate_shm,
    delegate_single_pixel_buffer, delegate_viewporter, delegate_xdg_shell,
    delegate_xdg_decoration,
    reexports::{
        calloop::{self, EventLoop, generic::Generic as GenericEvent},
        wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge,
        wayland_server::{
            self, Display, DisplayHandle,
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::{
                wl_buffer::WlBuffer, wl_output::WlOutput, wl_seat::WlSeat,
                wl_surface::WlSurface,
            },
        },
    },
    utils::Serial,
    wayland::{
        buffer::BufferHandler,
        compositor::{
            CompositorClientState, CompositorHandler, CompositorState,
        },
        dmabuf::{
            DmabufFeedbackBuilder, DmabufGlobal, DmabufHandler, DmabufState,
            ImportNotifier,
        },
        shell::xdg::{
            decoration::{XdgDecorationHandler, XdgDecorationState},
            PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler,
            XdgShellState,
        },
        presentation::PresentationState,
        shm::{ShmHandler, ShmState},
        single_pixel_buffer::SinglePixelBufferState,
        socket::ListeningSocketSource,
        viewporter::ViewporterState,
    },
};
use smithay::input::{Seat, SeatState, SeatHandler};
use smithay::input::dnd::DndGrabHandler;
use smithay::xwayland::{
    XWayland, XWaylandClientData, XWaylandEvent, X11Surface, X11Wm,
};
use smithay::xwayland::xwm::{
    XwmHandler, XwmId, Reorder as XwmReorder, ResizeEdge as XwmResizeEdge,
};
use smithay::wayland::xwayland_shell::{XWaylandShellHandler, XWaylandShellState};
use smithay::wayland::selection::SelectionTarget;
use smithay::utils::{Logical, Rectangle};
use smithay::delegate_xwayland_shell;
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as XdgDecorationMode;
use std::ffi::OsString;
use std::os::unix::io::OwnedFd;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

mod bridge;
mod ddm;
mod egl;
mod output;
mod process;
mod rawinput;
mod seat;
mod svg;
mod utils;
mod xdg_spec;

// Diagnostic: native eprintln goes to the Prism console (not latest.log), so
// also append XWayland status to a file we can read directly.
pub(crate) fn xlog(msg: &str) {
    use std::io::Write;
    eprintln!("{msg}");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("/tmp/wlc-xwayland.log")
    {
        let _ = writeln!(f, "{msg}");
    }
}

pub(crate) struct WaylandCraft<'a> {
    pub state: WLCState,
    pub event_loop: EventLoop<'a, WLCState>,
    pub bridge: BridgeState,
    pub egl: EGLHelper,
    pub xdg: XDGSpecHelper,
}

pub struct WLCState {
    pub display_handle: DisplayHandle,
    pub socket: OsString,
    pub compositor_state: CompositorState,
    pub shm_state: ShmState,
    pub xdg_state: XdgShellState,
    // Server-side decoration support (xdg-decoration). Advertising this makes
    // toolkits (SDL/libdecor, GTK, Qt) use server-side decorations instead of
    // pulling in client-side libdecor — which crashes here because libdecor-gtk
    // hits a Pango/GLib version mismatch inside the nested Steam runtime.
    pub xdg_decoration_state: XdgDecorationState,
    pub viewporter_state: ViewporterState,
    pub single_pixel_buffer_state: SinglePixelBufferState,
    pub presentation_state: PresentationState,
    pub dmabuf_state: DmabufState,
    pub dmabuf_global: DmabufGlobal,
    pub requests: WindowRequests,
    pub seat: WLCSeatState,
    pub data: WLCDataState,
    pub output: WLCOutput,
    // Built-in Xwayland support. The smithay Seat here has NO wl_seat global
    // (created via new_seat), so it does not conflict with WaylandCraft's own
    // hand-rolled seat; it only exists to satisfy X11Wm's trait bounds and to
    // drive X11 input focus. Actual input is still delivered by the custom seat.
    pub seat_state: SeatState<WLCState>,
    pub smithay_seat: Seat<WLCState>,
    pub xwayland_shell_state: XWaylandShellState,
    pub xwm: Option<X11Wm>,
    pub x11_windows: Vec<X11Surface>,
    pub xwayland_display: Option<u32>,
}

#[derive(Default)]
pub struct WindowRequests {
    pub minimize: Vec<ToplevelSurface>,
    pub maximize: Vec<ToplevelSurface>,
    pub unmaximize: Vec<ToplevelSurface>,
    pub fullscreen: Vec<ToplevelSurface>,
    pub unfullscreen: Vec<ToplevelSurface>,
    pub move_interactive: Vec<Serial>,
    pub resize_interactive: Vec<(Serial, ResizeEdge)>,
}

impl WLCState {
    fn new(disp: DisplayHandle, egl: &EGLHelper) -> Self {
        let compositor_state = CompositorState::new::<WLCState>(&disp);
        let shm_state = ShmState::new::<WLCState>(&disp, vec![]);
        let xdg_state = XdgShellState::new::<WLCState>(&disp);
        let xdg_decoration_state = XdgDecorationState::new::<WLCState>(&disp);
        let viewporter_state = ViewporterState::new::<WLCState>(&disp);
        let single_pixel_buffer_state =
            SinglePixelBufferState::new::<WLCState>(&disp);
        // CLOCK_MONOTONIC (1) — required by gamescope's wayland backend
        let presentation_state =
            PresentationState::new::<WLCState>(&disp, libc::CLOCK_MONOTONIC as u32);

        let mut dmabuf_state = DmabufState::new();
        let dmabuf_global = init_dmabuf(&disp, &mut dmabuf_state, egl);

        let seat = WLCSeatState::new();
        seat.create_globals(&disp);

        let data = WLCDataState::new(&disp);
        data.create_global();

        let output = WLCOutput::new(&disp);
        output.create_global();

        // smithay Seat WITHOUT a wl_seat global (new_seat), only to satisfy the
        // X11Wm bounds and route X11 keyboard focus. A keyboard/pointer are
        // added so X11 focus can be set; no wayland resources are advertised.
        let mut seat_state = SeatState::new();
        let mut smithay_seat = seat_state.new_seat("waylandcraft-x11");
        let _ = smithay_seat.add_keyboard(Default::default(), 200, 25);
        smithay_seat.add_pointer();
        let xwayland_shell_state = XWaylandShellState::new::<WLCState>(&disp);

        Self {
            display_handle: disp.clone(),
            socket: OsString::new(),
            compositor_state,
            shm_state,
            xdg_state,
            xdg_decoration_state,
            viewporter_state,
            single_pixel_buffer_state,
            presentation_state,
            dmabuf_state,
            dmabuf_global,
            requests: WindowRequests::default(),
            seat,
            data,
            output,
            seat_state,
            smithay_seat,
            xwayland_shell_state,
            xwm: None,
            x11_windows: vec![],
            xwayland_display: None,
        }
    }
}

fn init_dmabuf(
    disp: &DisplayHandle,
    state: &mut DmabufState,
    egl: &EGLHelper,
) -> DmabufGlobal {
    let render_node_path = egl.get_render_node();
    let render_node = DrmNode::from_path(render_node_path).unwrap().dev_id();

    let formats = egl.query_dmabuf_formats();

    let feedback = DmabufFeedbackBuilder::new(render_node, formats)
        .build()
        .unwrap();

    state.create_global_with_default_feedback::<WLCState>(disp, &feedback)
}

impl CompositorHandler for WLCState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(
        &self,
        client: &'a wayland_server::Client,
    ) -> &'a CompositorClientState {
        // The Xwayland client is created by smithay with XWaylandClientData,
        // not our WLCClient — handle both or we panic on X11 surfaces.
        if let Some(data) = client.get_data::<XWaylandClientData>() {
            return &data.compositor_state;
        }
        &client.get_data::<WLCClient>().unwrap().compositor_state
    }

    fn commit(&mut self, _surface: &WlSurface) {}
}

impl BufferHandler for WLCState {
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

impl ShmHandler for WLCState {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl DmabufHandler for WLCState {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(
        &mut self,
        _global: &DmabufGlobal,
        _dmabuf: Dmabuf,
        notifier: ImportNotifier,
    ) {
        let _ = notifier.successful::<WLCState>();
    }
}

impl XdgShellHandler for WLCState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        surface.send_configure();
    }

    fn new_popup(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
    ) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        surface.send_configure().expect("popup initial configure");
    }

    fn grab(&mut self, _surface: PopupSurface, _seat: WlSeat, _serial: Serial) {
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        surface.send_repositioned(token);
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        self.requests.minimize.push(surface);
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        self.requests.maximize.push(surface);
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        self.requests.unmaximize.push(surface);
    }

    fn fullscreen_request(
        &mut self,
        surface: ToplevelSurface,
        _output: Option<WlOutput>,
    ) {
        self.requests.fullscreen.push(surface);
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        self.requests.unfullscreen.push(surface);
    }

    fn move_request(
        &mut self,
        _surface: ToplevelSurface,
        _seat: WlSeat,
        serial: Serial,
    ) {
        self.requests.move_interactive.push(serial);
    }

    fn resize_request(
        &mut self,
        _surface: ToplevelSurface,
        _seat: WlSeat,
        serial: Serial,
        edges: ResizeEdge,
    ) {
        self.requests.resize_interactive.push((serial, edges));
    }
}

pub(crate) struct WLCClient {
    compositor_state: CompositorClientState,
}

impl WLCClient {
    fn new() -> Self {
        Self {
            compositor_state: CompositorClientState::default(),
        }
    }
}

impl ClientData for WLCClient {
    fn initialized(&self, _id: ClientId) {}

    fn disconnected(&self, _id: ClientId, _reason: DisconnectReason) {}
}

pub(crate) fn wlc_init(
    egl: EGLHelper,
) -> Result<WaylandCraft<'static>, Box<dyn std::error::Error>> {
    let event_loop: EventLoop<WLCState> = EventLoop::try_new()?;
    let display: Display<WLCState> = Display::new()?;
    let socket = ListeningSocketSource::new_auto()?;

    let mut state = WLCState::new(display.handle(), &egl);
    state.socket = socket.socket_name().to_os_string();

    let ev_handle = event_loop.handle();

    ev_handle
        .insert_source(socket, |stream, _, state| {
            let client = WLCClient::new();
            state
                .display_handle
                .insert_client(stream, Arc::new(client))
                .unwrap();
        })
        .unwrap();

    let display_source = GenericEvent::new(
        display,
        calloop::Interest::READ,
        calloop::Mode::Level,
    );
    ev_handle
        .insert_source(display_source, |_, display_io, state| {
            unsafe {
                display_io.get_mut().dispatch_clients(state).unwrap();
            }
            Ok(calloop::PostAction::Continue)
        })
        .unwrap();

    // Built-in Xwayland: spawn it and become its X11 window manager, so X11
    // apps (Steam, games) run as native WaylandCraft windows through our seat.
    xlog("[WLC-XWL] wlc_init: about to spawn XWayland on :42");
    match XWayland::spawn(
        &state.display_handle,
        // Pin to a fixed, uncommon display so it never collides with the host
        // X (:0) or a leftover xwayland-satellite (:1). Apps must use DISPLAY=:42.
        Some(42u32),
        std::iter::empty::<(String, String)>(),
        true,
        Stdio::null(),
        Stdio::null(),
        |_| {},
    ) {
        Ok((xwayland, xwl_client)) => {
            xlog("[WLC-XWL] XWayland::spawn OK, waiting for Ready");
            let wm_handle = ev_handle.clone();
            let res = ev_handle.insert_source(
                xwayland,
                move |event, _, data: &mut WLCState| match event {
                    XWaylandEvent::Ready {
                        x11_socket,
                        display_number,
                    } => {
                        xlog(&format!(
                            "[WLC-XWL] XWayland ready on DISPLAY=:{display_number}"
                        ));
                        match X11Wm::start_wm(
                            wm_handle.clone(),
                            &data.display_handle,
                            x11_socket,
                            xwl_client.clone(),
                        ) {
                            Ok(wm) => {
                                data.xwm = Some(wm);
                                data.xwayland_display = Some(display_number);
                                xlog("[WLC-XWL] X11Wm attached OK");
                            }
                            Err(e) => {
                                xlog(&format!("[WLC-XWL] X11Wm start FAILED: {e}"))
                            }
                        }
                    }
                    XWaylandEvent::Error => {
                        xlog("[WLC-XWL] XWayland event: ERROR (failed to start)")
                    }
                },
            );
            if let Err(e) = res {
                xlog(&format!("[WLC-XWL] insert xwayland source failed: {e}"));
            }
        }
        Err(e) => xlog(&format!("[WLC-XWL] XWayland::spawn FAILED: {e}")),
    }

    let xdg = XDGSpecHelper::init();

    let instance = WaylandCraft {
        state,
        event_loop,
        bridge: BridgeState::new(),
        egl,
        xdg,
    };
    Ok(instance)
}

impl<'a> WaylandCraft<'a> {
    pub fn update(&mut self) {
        let state = &mut self.state;
        let event_loop = &mut self.event_loop;
        event_loop.dispatch(Some(Duration::ZERO), state).unwrap();
        state.display_handle.flush_clients().unwrap();
    }
}

impl XdgDecorationHandler for WLCState {
    // Always force server-side decorations. This makes toolkits (SDL/libdecor,
    // GTK, Qt) skip client-side libdecor — libdecor-gtk crashes here because of a
    // Pango/GLib version mismatch inside the nested Steam runtime (the cascade of
    // GObject-CRITICAL -> segfault that kills CS2 with SDL_VIDEODRIVER=wayland).
    // We render windows on 3D surfaces and draw no real decorations, so
    // "server-side" effectively means "none", which is exactly right.
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(XdgDecorationMode::ServerSide);
        });
        toplevel.send_configure();
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, _mode: XdgDecorationMode) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(XdgDecorationMode::ServerSide);
        });
        toplevel.send_configure();
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(XdgDecorationMode::ServerSide);
        });
        toplevel.send_configure();
    }
}

delegate_compositor!(WLCState);
delegate_shm!(WLCState);
delegate_xdg_shell!(WLCState);
delegate_xdg_decoration!(WLCState);
delegate_viewporter!(WLCState);
delegate_single_pixel_buffer!(WLCState);
delegate_presentation!(WLCState);
delegate_dmabuf!(WLCState);
delegate_xwayland_shell!(WLCState);

// --- Built-in Xwayland support ---

impl SeatHandler for WLCState {
    type KeyboardFocus = X11Surface;
    type PointerFocus = X11Surface;
    type TouchFocus = X11Surface;

    fn seat_state(&mut self) -> &mut SeatState<WLCState> {
        &mut self.seat_state
    }
}

impl DndGrabHandler for WLCState {}

impl XWaylandShellHandler for WLCState {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.xwayland_shell_state
    }
}

impl XwmHandler for WLCState {
    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        self.xwm.as_mut().unwrap()
    }

    fn new_window(&mut self, _xwm: XwmId, window: X11Surface) {
        xlog(&format!("[WLC-XWL] xwm new_window id={:?}", window.window_id()));
        self.x11_windows.push(window);
    }

    fn new_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.x11_windows.push(window);
    }

    fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let _ = window.set_mapped(true);
        let geo = window.geometry();
        let _ = window.configure(Some(geo));
        xlog(&format!(
            "[WLC-XWL] xwm map_window_request id={:?} geo={:?}",
            window.window_id(),
            geo
        ));
    }

    fn mapped_override_redirect_window(
        &mut self,
        _xwm: XwmId,
        _window: X11Surface,
    ) {
    }

    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let _ = window.set_mapped(false);
    }

    fn destroyed_window(&mut self, _xwm: XwmId, window: X11Surface) {
        self.x11_windows.retain(|w| w != &window);
    }

    fn configure_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        _x: Option<i32>,
        _y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<XwmReorder>,
    ) {
        let mut geo = window.geometry();
        if let Some(width) = w {
            geo.size.w = width as i32;
        }
        if let Some(height) = h {
            geo.size.h = height as i32;
        }
        let _ = window.configure(Some(geo));
    }

    // X11 games (CS2) request fullscreen via _NET_WM_STATE_FULLSCREEN. smithay's
    // default impl does nothing, which leaves the window at the wrong size AND
    // never confirms the state back to the client — so SDL stays in an ambiguous
    // fullscreen state and its pointer warp/relative handling misbehaves (the
    // camera "rubber-bands"). Size the window to the whole output at (0,0) and
    // confirm the state, so Xwayland's warp emulator tracks against the correct
    // window rectangle.
    fn fullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let size = self.output.size();
        let mut geo = window.geometry();
        geo.loc.x = 0;
        geo.loc.y = 0;
        geo.size.w = size.w;
        geo.size.h = size.h;
        let _ = window.configure(Some(geo));
        let _ = window.set_fullscreen(true);
        xlog(&format!(
            "[WLC-XWL] fullscreen_request -> {}x{}",
            size.w, size.h
        ));
    }

    fn unfullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let _ = window.set_fullscreen(false);
    }

    fn maximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let size = self.output.size();
        let mut geo = window.geometry();
        geo.loc.x = 0;
        geo.loc.y = 0;
        geo.size.w = size.w;
        geo.size.h = size.h;
        let _ = window.configure(Some(geo));
        let _ = window.set_maximized(true);
    }

    fn unmaximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let _ = window.set_maximized(false);
    }

    fn configure_notify(
        &mut self,
        _xwm: XwmId,
        _window: X11Surface,
        _geometry: Rectangle<i32, Logical>,
        _above: Option<u32>,
    ) {
    }

    fn resize_request(
        &mut self,
        _xwm: XwmId,
        _window: X11Surface,
        _button: u32,
        _resize_edge: XwmResizeEdge,
    ) {
    }

    fn move_request(&mut self, _xwm: XwmId, _window: X11Surface, _button: u32) {}

    fn send_selection(
        &mut self,
        _xwm: XwmId,
        _selection: SelectionTarget,
        _mime_type: String,
        _fd: OwnedFd,
    ) {
    }
}
