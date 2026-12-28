//! Embedded SPICE consoles backed by spice-gtk's `libspice-client-glib`.
//!
//! Design notes:
//!
//! * The tunnel to each VM comes from the Incus daemon's own REST API
//!   (`crate::incus::open_console`), not the `incus` CLI: a `POST
//!   .../console?type=vga` hands back a data and a control websocket secret,
//!   mirroring what `incus console --type vga` does internally (see
//!   `client/incus_instances.go`'s `ConsoleInstanceDynamic` upstream) minus
//!   the CLI's own viewer-launch heuristics. We open the data websocket
//!   ourselves and proxy it onto a local Unix socket we create, because
//!   spice-client-glib's `Session` only knows how to dial a filesystem path.
//! * GLib objects are neither `Send` nor `Sync`, and a `GMainContext` can only
//!   be owned by one thread at a time. So *every* session shares one dedicated
//!   thread running one main loop; sessions are created on it by request.
//!   (A thread per session silently breaks: the second thread blocks forever
//!   waiting to acquire the context, so its input pump never runs.)
//! * Decoded frames leave that thread as owned pixel buffers; input events
//!   enter it through a plain channel polled from the loop.

use crate::{incus::VmId, incus_remote::Remote, scancode::button_mask};
use futures::channel::mpsc;
use futures::{SinkExt, StreamExt};
use gpui::RenderImage;
use image::Frame;
use smallvec::smallvec;
use spice_client_glib::prelude::*;
use spice_client_glib::{
    ChannelType, DisplayChannel, InputsChannel, MainChannel, Session, SurfaceFormat,
};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::runtime::Runtime;
use tokio::task::{JoinHandle, JoinSet};
use tokio_tungstenite::tungstenite::Message;

/// SPICE_MOUSE_MODE_* (spice-protocol enums.h).
const MOUSE_MODE_SERVER: i32 = 1;
const MOUSE_MODE_CLIENT: i32 = 2;

/// How often a changed surface is turned into a frame.
///
/// A rate cap, not just coalescing of spice-gtk's per-draw damage events:
/// every new frame is a distinct `RenderImage`, so the renderer uploads a
/// full-screen texture for it, while repaints *between* frames reuse the
/// cached one for free.
///
/// 60 matches the display; `INM_FPS` lowers it for hardware that cannot keep
/// up with a full-screen texture upload per frame.
fn frame_interval() -> Duration {
    static CACHED: OnceLock<Duration> = OnceLock::new();
    *CACHED.get_or_init(|| {
        let fps: u64 = std::env::var("INM_FPS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(60);
        Duration::from_millis(1000 / fps.clamp(1, 120))
    })
}

/// Background tokio runtime used for talking to the Incus daemon (HTTP,
/// websockets, the local proxy socket). (SPICE sessions run on the GLib
/// thread, not here.)
pub fn runtime() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| Runtime::new().expect("failed to start tokio runtime"))
}

pub enum StartError {
    AlreadyConnected,
    Message(String),
}

impl StartError {
    pub fn message(&self) -> String {
        match self {
            StartError::AlreadyConnected => "该虚拟机已有一个残留的控制台会话".to_string(),
            StartError::Message(m) => m.clone(),
        }
    }
}

/// Input events sent from the UI thread into the SPICE session.
pub enum InputEvent {
    MouseMotion {
        x: i32,
        y: i32,
    },
    MouseButton {
        button: i32,
        pressed: bool,
    },
    /// SPICE has no continuous wheel; each notch is a press+release of
    /// button 4 (up) or 5 (down), the X11 wheel-button convention.
    MouseScroll {
        button: i32,
    },
    KeyPress(u32),
    KeyRelease(u32),
    Shutdown,
}

/// The two flags that pace frame production, kept together because they are
/// only ever correct when reasoned about as a pair.
///
/// Producing a frame is a ~4MB surface conversion plus a full-screen texture
/// upload, so it happens only when the console is on screen *and* the UI is
/// not still holding the last frame. `in_flight` is the half that bites: it
/// is set by the producer and cleared by the UI, which means a frame that
/// reaches the UI without provoking a repaint leaves it set forever and the
/// producer never builds another — a permanently black console.
#[derive(Clone)]
pub struct FrameBudget {
    /// Whether this console is the one on screen.
    visible: Arc<AtomicBool>,
    /// Set when a frame has been handed to the UI and not yet painted.
    in_flight: Arc<AtomicBool>,
}

impl FrameBudget {
    /// A console starts visible: it is opened because the user wants to see it.
    fn new() -> Self {
        Self {
            visible: Arc::new(AtomicBool::new(true)),
            in_flight: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Whether the producer may build a frame right now.
    fn may_produce(&self) -> bool {
        self.visible.load(Ordering::Relaxed) && !self.in_flight.load(Ordering::Relaxed)
    }

    /// A frame has been handed over and is not painted yet.
    fn took_frame(&self) {
        self.in_flight.store(true, Ordering::Relaxed);
    }

    /// The UI has painted what it was given.
    fn painted(&self) {
        self.in_flight.store(false, Ordering::Relaxed);
    }

    /// Hidden consoles stop converting: a 1280x800 surface would otherwise
    /// cost that copy up to 60 times a second for pixels nobody sees.
    ///
    /// Coming back on screen also cancels any outstanding debt — whatever the
    /// UI was still owed a paint for is stale now, and leaving `in_flight` set
    /// would stop the producer from building the fresh frame this console is
    /// about to need.
    fn set_visible(&self, visible: bool) {
        if visible {
            self.painted();
        }
        self.visible.store(visible, Ordering::Relaxed);
    }
}

pub struct ConsoleHandle {
    input: std_mpsc::Sender<InputEvent>,
    budget: FrameBudget,
    /// Live pointer mode, so the UI can tell absolute from relative.
    mouse_mode: Arc<AtomicI32>,
    _proxy: Option<ConsoleProxy>,
    failure: Arc<Mutex<Option<String>>>,
}

impl ConsoleHandle {
    #[cfg(test)]
    pub fn recording() -> (Self, std_mpsc::Receiver<InputEvent>) {
        let (input, rx) = std_mpsc::channel();
        (
            Self {
                input,
                budget: FrameBudget::new(),
                mouse_mode: Arc::new(AtomicI32::new(MOUSE_MODE_CLIENT)),
                _proxy: None,
                failure: Arc::default(),
            },
            rx,
        )
    }

    pub fn failure(&self) -> Option<String> {
        self.failure.lock().unwrap().clone()
    }
    pub fn send_input(&self, event: InputEvent) {
        let _ = self.input.send(event);
    }

    /// Called once the UI has painted the frame it was given, releasing the
    /// producer to build the next one.
    pub fn frame_painted(&self) {
        self.budget.painted();
    }

    pub fn set_visible(&self, visible: bool) {
        self.budget.set_visible(visible);
    }

    /// True once the guest agent has enabled absolute pointer positioning.
    pub fn absolute_pointer(&self) -> bool {
        self.mouse_mode.load(Ordering::Relaxed) == MOUSE_MODE_CLIENT
    }

    /// Ask the SPICE session to shut down, then tear the tunnel down by
    /// dropping the proxy.
    pub fn stop(self) {
        let _ = self.input.send(InputEvent::Shutdown);
        // `_proxy`'s `Drop` does the rest.
    }
}

/// Unlinks the proxy socket when the tunnel goes away — including down every
/// error path in [`start_console`], which is exactly where the file used to
/// be left behind.
struct SocketFile(PathBuf);

impl Drop for SocketFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The bridge between the Incus operation's websockets and the local Unix
/// socket spice-client-glib dials into.
///
/// Tearing this down is `Drop`'s job, not the caller's. Dropping a tokio
/// `JoinHandle` only *detaches* the task, so an earlier version of this
/// comment claiming a drop tore the tunnel down was wrong in a way that
/// leaked: every `?` in `start_console` left the accept loop, the control
/// drain, the per-channel pumps and the socket file running, and the daemon
/// went on considering the console attached — so the next attempt to open it
/// hit `AlreadyConnected` and forced the user through "强制接管".
struct ConsoleProxy {
    data_task: JoinHandle<()>,
    control_task: JoinHandle<()>,
    /// Dropped last, after the tasks that use it are aborted.
    _socket: SocketFile,
}

impl Drop for ConsoleProxy {
    fn drop(&mut self) {
        self.data_task.abort();
        self.control_task.abort();
    }
}

/// A local path no other `inm` console tab is using yet. Good enough for a
/// single-user desktop app — collisions would need the same pid to hand out
/// the same counter value twice, which can't happen within one process.
fn unique_socket_path() -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("inm-spice-{}-{n}.sock", std::process::id()))
}

/// Shuttle bytes between spice-client-glib's local connection and the
/// operation's SPICE data websocket until either side closes.
///
/// The two directions are raced, not joined. Joining them deadlocked: they
/// never cancel each other, and `tokio::io::split`'s halves share one fd, so
/// dropping the write half does not shut the socket down. A finished
/// `to_local` therefore left `to_ws` parked on a `read` that spice-gtk had no
/// reason to end, one leaked task per SPICE channel.
///
/// It also broke disconnect detection, which matters more: display and cursor
/// are effectively server→client only, so their `to_ws` sees neither a write
/// error nor EOF, and spice-gtk never learns those channels died. Whether the
/// UI noticed a dropped console came down to how soon spice-gtk's own ping
/// happened to fail on the main channel. Closing both halves as soon as
/// either direction ends makes that deterministic.
async fn pump_console_data(
    local: UnixStream,
    ws: tokio_tungstenite::WebSocketStream<crate::incus_remote::Connection>,
) {
    let (mut ws_write, mut ws_read) = ws.split();
    let (mut local_read, mut local_write) = tokio::io::split(local);

    let to_ws = async {
        let mut buf = [0u8; 16 * 1024];
        loop {
            match local_read.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if ws_write
                        .send(Message::Binary(buf[..n].to_vec().into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
    };

    let to_local = async {
        while let Some(msg) = ws_read.next().await {
            match msg {
                Ok(Message::Binary(data)) => {
                    if local_write.write_all(&data).await.is_err() {
                        break;
                    }
                }
                Ok(Message::Close(_)) | Err(_) => break,
                _ => {}
            }
        }
        // Half of the split; shutting it down closes the shared fd, which is
        // what unblocks `local_read` in the other direction.
        let _ = local_write.shutdown().await;
    };

    tokio::select! {
        _ = to_ws => {}
        _ = to_local => {}
    }

    // Whichever direction lost the race is cancelled by `select!` dropping
    // it, so close both ends explicitly rather than relying on that drop.
    let _ = ws_write.close().await;
    let _ = local_write.shutdown().await;
}

/// Open a VM's SPICE console via the daemon's own REST API and proxy it onto
/// a fresh local Unix socket, so the rest of this module can keep using
/// spice-client-glib's path-based `Session::set_unix_path` unchanged.
async fn spawn_incus_console(
    remote: Arc<Remote>,
    id: &VmId,
    force: bool,
    failure: Arc<Mutex<Option<String>>>,
) -> Result<(ConsoleProxy, PathBuf), StartError> {
    const ALREADY_CONNECTED: &str =
        "This console is already connected. Force is required to take it over.";

    let op = crate::incus::open_console(&remote, id, force)
        .await
        .map_err(|e| {
            if e == ALREADY_CONNECTED {
                StartError::AlreadyConnected
            } else {
                StartError::Message(e)
            }
        })?;

    // Bind before anything is spawned, so a failure here (a full or read-only
    // TMPDIR, a path over `sun_path`'s 104-byte limit) cannot strand a
    // half-built tunnel that keeps the console attached daemon-side.
    let socket_path = unique_socket_path();
    let _ = std::fs::remove_file(&socket_path);
    let listener = UnixListener::bind(&socket_path)
        .map_err(|e| StartError::Message(format!("无法创建本地代理 socket: {e}")))?;
    // From here on the file is owned: every `?` below unlinks it again.
    let socket_file = SocketFile(socket_path.clone());

    // The control channel just needs to stay open for the daemon to consider
    // this console attached; there is nothing to send for a VGA console (that
    // is only used for text-console resize events), so just drain it and let
    // it fall over silently if the daemon closes it.
    let control_ws = crate::incus::operation_websocket(&remote, &op.id, &op.control_secret)
        .await
        .map_err(StartError::Message)?;
    let control_task = runtime().spawn(async move {
        let mut control_ws = control_ws;
        while control_ws.next().await.is_some() {}
    });

    // SPICE opens one connection per channel (main, display, inputs, cursor,
    // ...), not one connection for the whole session — so keep accepting,
    // and give every new local connection its own fresh websocket against
    // the same data secret. This mirrors incus's own `ConsoleInstanceDynamic`
    // upstream, whose returned function is explicitly meant to be called
    // once per connection.
    let operation_id = op.id.clone();
    let data_secret = op.data_secret.clone();
    let data_task = runtime().spawn(async move {
        // Dropping the accept loop also cancels every per-channel pump.
        let mut pumps = JoinSet::new();
        loop {
            let Ok((conn, _)) = listener.accept().await else {
                break;
            };
            let operation_id = operation_id.clone();
            let data_secret = data_secret.clone();
            let remote = remote.clone();
            let failure = failure.clone();
            while pumps.try_join_next().is_some() {}
            pumps.spawn(async move {
                match crate::incus::operation_websocket(&remote, &operation_id, &data_secret).await
                {
                    Ok(ws) => pump_console_data(conn, ws).await,
                    Err(msg) => {
                        *failure.lock().unwrap() = Some(format!("SPICE 数据通道连接失败：{msg}"))
                    }
                }
            });
        }
    });

    Ok((
        ConsoleProxy {
            data_task,
            control_task,
            _socket: socket_file,
        },
        socket_path,
    ))
}

/// Copy the primary surface into a gpui image.
///
/// spice-gtk hands us a 32-bit surface whose bytes are already in BGRA order
/// on a little-endian host — the same order `RenderImage` wants — so the
/// pixels only need a stride-aware copy, not a channel swap.
fn primary_to_image(display: &DisplayChannel) -> Option<Arc<RenderImage>> {
    let primary = display.primary(0)?;
    if !matches!(
        primary.format(),
        Ok(SurfaceFormat::_32XRGB) | Ok(SurfaceFormat::_32ARGB)
    ) {
        return None;
    }

    let width = primary.width();
    let height = primary.height();
    let stride = primary.stride();
    if width == 0 || height == 0 {
        return None;
    }

    let src = primary.data();
    let row_bytes = width * 4;
    let mut pixels: Vec<u8> = Vec::with_capacity(row_bytes * height);

    for y in 0..height {
        let start = y * stride;
        let end = start + row_bytes;
        if end > src.len() {
            return None;
        }
        pixels.extend_from_slice(&src[start..end]);

        // Force alpha opaque on the row just copied, while it is still hot in
        // cache: the X in 32XRGB carries no alpha, and a zero alpha renders
        // fully transparent. Doing it per row avoids a second full pass over
        // the whole ~4MB buffer.
        let row = &mut pixels[y * row_bytes..];
        let (head, words, tail) = unsafe { row.align_to_mut::<u32>() };
        if head.is_empty() && tail.is_empty() {
            for px in words {
                *px |= 0xFF00_0000;
            }
        } else {
            for px in row.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
        }
    }

    let buffer = image::RgbaImage::from_raw(width as u32, height as u32, pixels)?;

    Some(Arc::new(RenderImage::new(smallvec![Frame::new(buffer)])))
}

/// A request to create a session, handed to the shared GLib thread.
struct SessionRequest {
    socket: PathBuf,
    budget: FrameBudget,
    mouse_mode: Arc<AtomicI32>,
    frames: mpsc::UnboundedSender<Arc<RenderImage>>,
    inputs: std_mpsc::Receiver<InputEvent>,
    failure: Arc<Mutex<Option<String>>>,
    ready: std_mpsc::Sender<Result<(), String>>,
}

/// Create one SPICE session. Must run *on* the GLib thread.
fn build_session(req: SessionRequest) -> Result<(), String> {
    let session = Session::new();
    session.set_unix_path(Some(&req.socket.to_string_lossy()));

    let inputs_channel: Rc<RefCell<Option<InputsChannel>>> = Rc::new(RefCell::new(None));
    let display_channel: Rc<RefCell<Option<DisplayChannel>>> = Rc::new(RefCell::new(None));
    // Set by damage/mark signals; consumed by the frame timer below.
    let dirty = Rc::new(Cell::new(false));
    // Whether the guest accepts absolute pointer positions. Without a guest
    // agent the server stays in relative ("server") mode and absolute
    // positions are simply ignored.
    let mouse_mode = req.mouse_mode.clone();
    let alive = Rc::new(Cell::new(true));

    {
        let inputs_channel = inputs_channel.clone();
        let display_channel = display_channel.clone();
        let dirty = dirty.clone();
        let mouse_mode = mouse_mode.clone();

        session.connect_channel_new(move |_session, channel| {
            match ChannelType::try_from(channel.channel_type()) {
                Ok(ChannelType::Display) => {
                    if let Ok(display) = channel.clone().downcast::<DisplayChannel>() {
                        // Just flag the surface as changed; converting it here
                        // would run once per drawing op.
                        let d1 = dirty.clone();
                        display.connect_display_invalidate(move |_, _, _, _, _| d1.set(true));
                        let d2 = dirty.clone();
                        display.connect_display_mark(move |_, _| d2.set(true));
                        let d3 = dirty.clone();
                        display.connect_display_primary_create(move |_| d3.set(true));

                        *display_channel.borrow_mut() = Some(display);
                    }
                    ChannelExt::connect(channel);
                }
                Ok(ChannelType::Inputs) => {
                    if let Ok(inputs) = channel.clone().downcast::<InputsChannel>() {
                        *inputs_channel.borrow_mut() = Some(inputs);
                    }
                    ChannelExt::connect(channel);
                }
                Ok(ChannelType::Main) => {
                    if let Ok(main) = channel.clone().downcast::<MainChannel>() {
                        // Only *observe* the mode here. channel-new is emitted
                        // from inside the channel's constructor, so the object
                        // is not usable yet: calling request_mouse_mode() at
                        // this point segfaults inside spice-gtk. It negotiates
                        // client (absolute) mode on its own once the guest
                        // agent connects; until then we drive relative motion.
                        let mode_slot = mouse_mode.clone();
                        main.connect_mouse_mode_notify(move |main| {
                            mode_slot.store(main.mouse_mode(), Ordering::Relaxed);
                        });
                    }
                    ChannelExt::connect(channel);
                }
                _ => {
                    ChannelExt::connect(channel);
                }
            }
        });
    }

    // Fires both for a deliberate `session.disconnect()` (see the input pump's
    // Shutdown handling below) and for the guest/network dropping out from
    // under us. Either way `alive` going false stops the frame timer and
    // drops `frames`, which is how the UI side learns the console is gone —
    // it otherwise has no way to notice a connection that died silently.
    {
        let alive = alive.clone();
        session.connect_disconnected(move |_| {
            alive.set(false);
        });
    }

    if !session.connect() {
        return Err("SPICE 会话连接失败".into());
    }
    let _ = req.ready.send(Ok(()));

    // Frame timer: at most one full-surface conversion per interval.
    {
        let display_channel = display_channel.clone();
        let dirty = dirty.clone();
        let alive = alive.clone();
        let frames = req.frames;
        let budget = req.budget;
        let mut first_frame = true;
        let mut since = std::time::Instant::now();
        let failure = req.failure;
        glib::source::timeout_add_local(frame_interval(), move || {
            if !alive.get() {
                return glib::ControlFlow::Break;
            }
            // Leave `dirty` set while hidden, so becoming visible again paints
            // the current screen on the very next tick.
            // Backpressure: never build a frame while the UI still owes us a
            // paint for the last one. Producing at a fixed rate regardless
            // makes the renderer allocate and upload a full-screen texture per
            // frame; on gpui's Vulkan backend the main thread then spins in
            // wait_for_gpu and the whole window stops responding. Waiting for
            // the paint adapts to whatever the GPU can actually sustain —
            // 60fps on Metal, less on a slow Vulkan path — with no magic
            // number to tune.
            if !budget.may_produce() {
                since = std::time::Instant::now();
                return glib::ControlFlow::Continue;
            }
            if first_frame && since.elapsed() >= Duration::from_secs(30) {
                failure
                    .lock()
                    .unwrap()
                    .get_or_insert_with(|| "等待控制台首帧超时，请重新连接".into());
                alive.set(false);
                return glib::ControlFlow::Break;
            }
            if dirty.replace(false) {
                match display_channel.borrow().as_ref().and_then(primary_to_image) {
                    Some(image) => {
                        first_frame = false;
                        budget.took_frame();
                        if frames.unbounded_send(image).is_err() {
                            alive.set(false);
                            return glib::ControlFlow::Break;
                        }
                    }
                    // Put the damage back. `primary_to_image` returns None
                    // while the surface is still being set up or is not 32-bit
                    // yet, and clearing `dirty` for an attempt that produced
                    // nothing would drop that damage for good: on a static
                    // guest screen the next invalidate can be minutes away, so
                    // the console would sit blank until the user moved the
                    // mouse in it.
                    None => dirty.set(true),
                }
            }
            glib::ControlFlow::Continue
        });
    }

    // Input pump. Owns the session, so dropping this source disconnects.
    {
        let inputs_rx = req.inputs;
        let alive = alive.clone();
        let mut last_pos: Option<(i32, i32)> = None;
        // Bitmask of currently-held SPICE_MOUSE_BUTTON_MASK_* bits. Motion and
        // position events must carry this: it is how the guest's pointer
        // device knows a button is still down mid-drag. Sending 0 there (as
        // opposed to just on button_press/release) makes a held-button drag
        // look to the guest like the button released the instant the mouse
        // moves — window drags and click-drag text selection both silently
        // stop working, while plain clicks still land fine.
        let mut button_state: i32 = 0;
        let session = session.clone();

        glib::source::timeout_add_local(Duration::from_millis(4), move || {
            // Drain everything queued this tick, collapsing runs of motion
            // into a single final position: sending every intermediate point
            // floods the guest and makes the pointer lag behind.
            let mut pending_motion: Option<(i32, i32)> = None;
            let mut actions: Vec<InputEvent> = Vec::new();

            loop {
                match inputs_rx.try_recv() {
                    Ok(InputEvent::Shutdown) | Err(std_mpsc::TryRecvError::Disconnected) => {
                        alive.set(false);
                        session.disconnect();
                        return glib::ControlFlow::Break;
                    }
                    Ok(InputEvent::MouseMotion { x, y }) => pending_motion = Some((x, y)),
                    Ok(other) => {
                        // A click must land at the position that preceded it,
                        // so flush the motion first.
                        if let Some((x, y)) = pending_motion.take() {
                            actions.push(InputEvent::MouseMotion { x, y });
                        }
                        actions.push(other);
                    }
                    Err(std_mpsc::TryRecvError::Empty) => break,
                }
            }
            if let Some((x, y)) = pending_motion {
                actions.push(InputEvent::MouseMotion { x, y });
            }

            if let Some(inputs) = inputs_channel.borrow().as_ref() {
                for event in actions {
                    match event {
                        InputEvent::MouseMotion { x, y } => {
                            if mouse_mode.load(Ordering::Relaxed) == MOUSE_MODE_CLIENT {
                                inputs.position(x, y, 0, button_state);
                            } else if let Some((px, py)) = last_pos {
                                // Relative mode: the guest moves by deltas.
                                let (dx, dy) = (x - px, y - py);
                                if dx != 0 || dy != 0 {
                                    inputs.motion(dx, dy, button_state);
                                }
                            }
                            last_pos = Some((x, y));
                        }
                        InputEvent::MouseButton { button, pressed } => {
                            if pressed {
                                button_state |= button_mask(button);
                                inputs.button_press(button, button_state);
                            } else {
                                button_state &= !button_mask(button);
                                inputs.button_release(button, button_state);
                            }
                        }
                        InputEvent::MouseScroll { button } => {
                            button_state |= button_mask(button);
                            inputs.button_press(button, button_state);
                            button_state &= !button_mask(button);
                            inputs.button_release(button, button_state);
                        }
                        InputEvent::KeyPress(code) => inputs.key_press(code),
                        InputEvent::KeyRelease(code) => inputs.key_release(code),
                        InputEvent::Shutdown => unreachable!(),
                    }
                }
            }
            glib::ControlFlow::Continue
        });
    }

    Ok(())
}

/// The single GLib thread every session runs on.
fn session_requests() -> &'static std_mpsc::Sender<SessionRequest> {
    static TX: OnceLock<std_mpsc::Sender<SessionRequest>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = std_mpsc::channel::<SessionRequest>();
        std::thread::spawn(move || {
            // The *default* main context, deliberately: with a custom context
            // pushed as thread-default the loop never dispatched its sources
            // (verified with a plain glib timeout — it simply never fired).
            // Running the default context here is safe because the UI thread
            // runs gpui's own loop and never touches GLib.
            let main_loop = glib::MainLoop::new(None, false);

            glib::source::timeout_add_local(Duration::from_millis(10), move || {
                while let Ok(req) = rx.try_recv() {
                    let ready = req.ready.clone();
                    if let Err(e) = build_session(req) {
                        let _ = ready.send(Err(e));
                    }
                }
                glib::ControlFlow::Continue
            });

            main_loop.run();
        });
        tx
    })
}

pub async fn start_console(
    remote: Arc<Remote>,
    id: VmId,
    force: bool,
) -> Result<(ConsoleHandle, mpsc::UnboundedReceiver<Arc<RenderImage>>), StartError> {
    let failure = Arc::default();
    let (proxy, socket) = spawn_incus_console(remote, &id, force, Arc::clone(&failure)).await?;

    let (frame_tx, frame_rx) = mpsc::unbounded();
    let (input_tx, input_rx) = std_mpsc::channel();
    let (ready_tx, ready_rx) = std_mpsc::channel();
    let mouse_mode = Arc::new(AtomicI32::new(MOUSE_MODE_SERVER));
    let budget = FrameBudget::new();

    session_requests()
        .send(SessionRequest {
            socket,
            budget: budget.clone(),
            mouse_mode: mouse_mode.clone(),
            frames: frame_tx,
            inputs: input_rx,
            failure: failure.clone(),
            ready: ready_tx,
        })
        .map_err(|_| StartError::Message("SPICE 线程已退出".into()))?;

    let ready = tokio::task::spawn_blocking(move || {
        ready_rx
            .recv_timeout(Duration::from_secs(20))
            .unwrap_or_else(|_| Err("等待 SPICE 会话建立超时".into()))
    })
    .await
    .map_err(|e| StartError::Message(e.to_string()))?;

    if let Err(msg) = ready {
        return Err(StartError::Message(msg));
    }

    Ok((
        ConsoleHandle {
            input: input_tx,
            budget,
            mouse_mode,
            failure,
            _proxy: Some(proxy),
        },
        frame_rx,
    ))
}

#[cfg(test)]
mod tests {
    use super::FrameBudget;

    #[test]
    fn a_fresh_console_may_produce_immediately() {
        assert!(FrameBudget::new().may_produce());
    }

    #[test]
    fn a_frame_in_flight_blocks_the_next_one_until_it_is_painted() {
        let budget = FrameBudget::new();
        budget.took_frame();
        assert!(!budget.may_produce(), "还欠一次绘制时不该再产帧");
        budget.painted();
        assert!(budget.may_produce());
    }

    #[test]
    fn a_hidden_console_produces_nothing() {
        let budget = FrameBudget::new();
        budget.set_visible(false);
        assert!(!budget.may_produce());
    }

    /// The black-console regression.
    ///
    /// A frame that reached the UI without provoking a repaint left
    /// `in_flight` set with nothing able to clear it, so the producer stopped
    /// for good. Coming back on screen has to cancel that debt — otherwise
    /// the console stays black even once it is the tab being looked at.
    #[test]
    fn becoming_visible_again_clears_a_frame_that_was_never_painted() {
        let budget = FrameBudget::new();
        budget.took_frame();
        budget.set_visible(false);
        budget.set_visible(true);
        assert!(
            budget.may_produce(),
            "重新显示后必须能继续产帧，否则控制台永远黑屏"
        );
    }

    #[test]
    fn hiding_does_not_forgive_an_unpainted_frame() {
        // Only *becoming visible* cancels the debt; going away must not, or a
        // frame the UI is genuinely still holding would be double-counted.
        let budget = FrameBudget::new();
        budget.took_frame();
        budget.set_visible(false);
        budget.set_visible(true);
        budget.took_frame();
        assert!(!budget.may_produce());
    }

    /// Both halves are `Arc`, so the producer's clone and the UI's clone have
    /// to be looking at the same flags — a `#[derive(Clone)]` that deep-copied
    /// them would make every test above pass and the app still hang.
    #[test]
    fn clones_share_state() {
        let producer = FrameBudget::new();
        let ui = producer.clone();
        producer.took_frame();
        assert!(!ui.may_produce());
        ui.painted();
        assert!(producer.may_produce());
    }
}
