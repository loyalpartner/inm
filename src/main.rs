mod audio;
mod diagnostics;
mod shortcuts;
use shortcuts::Action as Shortcut;
mod incus;
mod incus_remote;
mod input_source;
mod inventory;
mod navigation;
mod profiles;
mod provider;
mod rdp;
mod rdp_clipboard;
mod rdp_credentials;
mod rdp_session;
mod remote_command;
mod scancode;
mod screenshot;
mod session;
mod spice_session;
mod ui;
mod vnc;
mod vnc_session;
mod workspace;

use gpui::{
    App, AppContext, Application, Bounds, Context, InteractiveElement, IntoElement, ParentElement,
    PromptLevel, Render, RenderImage, SharedString, Styled, Window, WindowBounds, WindowOptions,
    div, prelude::FluentBuilder, px, size,
};
use incus::{Vm, VmId};
use incus_remote::Remote;
use provider::{Choice, Resource};
use scancode::{SPICE_BUTTON_WHEEL_DOWN, SPICE_BUTTON_WHEEL_UP};
use screenshot::Screenshot;
use session::InputEvent;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

/// Pixel distance treated as one wheel notch, for the precise `Pixels` delta
/// a trackpad reports.
const SCROLL_NOTCH: f32 = 24.0;

/// `ScrollDelta::Lines` magnitude for one physical wheel notch. gpui's own
/// Linux backends (x11 and wayland) hard-code a `SCROLL_LINES = 3.0`
/// multiplier onto every discrete wheel event, so one click there reports
/// 3.0, not 1.0 as on macOS — without correcting for it, Linux scrolls 3x too
/// fast.
#[cfg(target_os = "linux")]
const SCROLL_LINES_PER_NOTCH: f32 = 3.0;
#[cfg(not(target_os = "linux"))]
const SCROLL_LINES_PER_NOTCH: f32 = 1.0;

/// How often the instance list is re-read even when the event stream has
/// reported nothing — see [`Workspace::start_refresh_watchdog`]. Long,
/// because events carry the latency-sensitive updates; this only has to
/// bound how long a *broken* stream can hide.
const WATCHDOG_INTERVAL: Duration = Duration::from_secs(60);

/// How long to wait before redialling the event stream after it drops or
/// fails to connect, and the ceiling that delay doubles up to while it keeps
/// failing.
const EVENT_RECONNECT_BACKOFF: Duration = Duration::from_secs(5);
const EVENT_RECONNECT_BACKOFF_MAX: Duration = Duration::from_secs(60);

/// A stream that stayed connected at least this long counts as healthy, so
/// the next reconnect starts from the short delay again.
const EVENT_HEALTHY_AFTER: Duration = Duration::from_secs(60);

/// What a context-menu row does when clicked. Boxed because each row closes
/// over a different instance and action.
type MenuAction<T> = Box<dyn Fn(&mut T, &mut Window, &mut Context<T>)>;

/// The power operations the context menu offers. They differ only in which
/// daemon call they make, so they share one code path rather than three
/// identical copies of the spawn/report/refresh dance.
#[derive(Clone, Copy)]
enum PowerAction {
    Start,
    Stop,
    Restart,
}

impl PowerAction {
    async fn run(self, remote: &Remote, id: &VmId) -> Result<(), String> {
        match self {
            PowerAction::Start => incus::start(remote, id).await,
            PowerAction::Stop => incus::stop(remote, id).await,
            PowerAction::Restart => incus::restart(remote, id).await,
        }
    }
}

/// What the event-stream reader hands the UI.
enum ListChange {
    /// One instance changed.
    Event(incus::InstanceEvent),
    /// The stream just (re)connected, so anything that happened while it was
    /// down was missed and the list has to be re-read from scratch.
    Resync,
}

mod theme {
    use gpui::{Rgba, rgb};

    pub fn bg() -> Rgba {
        rgb(0x1e1e1e)
    }
    pub fn panel() -> Rgba {
        rgb(0x252526)
    }
    pub fn border() -> Rgba {
        rgb(0x3c3c3c)
    }
    pub fn text() -> Rgba {
        rgb(0xd4d4d4)
    }
    pub fn dim() -> Rgba {
        rgb(0x8a8a8a)
    }
    pub fn faint() -> Rgba {
        rgb(0x6e7681)
    }
    pub fn accent() -> Rgba {
        rgb(0x0e93d8)
    }
    pub fn running() -> Rgba {
        rgb(0x3fb950)
    }
    pub fn danger() -> Rgba {
        rgb(0xf14c4c)
    }
    pub fn selected() -> Rgba {
        rgb(0x37373d)
    }
    pub fn hover() -> Rgba {
        rgb(0x2d2d2e)
    }

    /// The same colour at a given alpha, for group fills.
    pub fn tint(color: Rgba, alpha: f32) -> Rgba {
        Rgba { a: alpha, ..color }
    }

    /// A stable colour per project, so a group keeps its identity across
    /// restarts and never depends on tab order.
    pub fn group(project: &str) -> Rgba {
        const PALETTE: [u32; 8] = [
            0x5b9bd5, // blue
            0x57a773, // green
            0xd08770, // orange
            0xb48ead, // purple
            0xd6a44c, // yellow
            0xc9737e, // red
            0x4fb0c6, // cyan
            0x9aa0a6, // grey
        ];
        let hash = project.bytes().fold(0usize, |acc, b| {
            acc.wrapping_mul(31).wrapping_add(b as usize)
        });
        rgb(PALETTE[hash % PALETTE.len()])
    }
}

/// The running/stopped indicator shared by the sidebar and the palette.
/// Fold or unfold `key` in a collapsed-set.
fn toggle_collapsed(list: &mut Vec<SharedString>, key: &SharedString) {
    match list.iter().position(|p| p == key) {
        Some(pos) => {
            list.remove(pos);
        }
        None => list.push(key.clone()),
    }
}

/// One open console tab: a live embedded session plus its latest frame. Tabs stay
/// connected while in the background, which is the point — switching back is
/// instant instead of a fresh connect.
struct ConsoleTab {
    frames: diagnostics::Frames,
    last_audio: Option<audio::AudioStatus>,
    started: std::time::Instant,
    serial: u64,
    id: Resource,
    handle: session::ConsoleHandle,
    frame: Option<Arc<RenderImage>>,
    challenge: Option<rdp_session::Challenge>,
    rdp: Option<rdp_session::Control>,
    monitor: ui::MonitorView,
    dual_confirmed: bool,
    vnc_screens: Option<[session::Screen; 2]>,
    fullscreen_size: Option<rdp_session::Desktop>,
    hidpi: bool,
    restored: bool,
    disconnected: Option<String>,
    reconnecting: Option<u8>,
    received_frame: bool,
    quality: rdp_session::Quality,
    /// Leftover fractional wheel movement below one notch, per tab so
    /// switching tabs mid-scroll doesn't carry another guest's remainder.
    scroll_remainder: f32,
    horizontal_remainder: f32,
}

impl ConsoleTab {
    fn accepts_keys(&self) -> bool {
        !self.restored
            && self.challenge.is_none()
            && (matches!(self.id, Resource::Incus { .. }) || self.frame.is_some())
    }

    fn can_resize(&self) -> bool {
        self.frame.is_some()
            && self.challenge.is_none()
            && self
                .rdp
                .as_ref()
                .is_some_and(|control| control.resize.is_some())
    }

    /// Guest resolution, straight from the frame — no second copy to keep in
    /// sync with it.
    fn frame_size(&self) -> Option<(u32, u32)> {
        let size = self.frame.as_ref()?.size(0);
        Some((u32::from(size.width), u32::from(size.height)))
    }
}

/// Quick-open state: a substring query over "project/name" plus the row the
/// arrow keys have landed on.
struct Palette {
    query: String,
    /// The highlighted resource itself. An index would silently point at a different
    /// machine when the background refresh reorders the matches.
    selected: Option<Resource>,
}

impl Palette {
    fn position(&self, rows: &[Choice]) -> Option<usize> {
        let id = self.selected.as_ref()?;
        rows.iter().position(|row| &row.id == id)
    }
}

/// How long a notice stays on the status bar before it takes itself down.
const NOTICE_LIFETIME: Duration = Duration::from_secs(5);

/// How many status-bar messages are kept before the oldest is dropped. The
/// strip is one line; more than this and the newest would be pushed off it.
const MAX_MESSAGES: usize = 3;

/// A status-bar message.
///
/// A list rather than the two single slots this replaced (`error` and
/// `notice`): with one slot each, two operations failing close together left
/// only the second one visible, and the first was never seen at all.
struct Message {
    id: u64,
    text: SharedString,
    severity: Severity,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Severity {
    ListError,
    Error,
    /// Something happened worth mentioning; expires on its own.
    Notice,
}

/// The menu or dialog currently up.
///
/// One field rather than six independent `Option`/`bool`s, because these are
/// mutually exclusive and were not being treated as such: "context menu and
/// rename dialog both open" was representable, closing one meant remembering
/// to clear the right field at 14 different call sites, and `dismiss_overlay`
/// silently forgot the remote switcher — so Escape closed every overlay
/// except that one. As a single enum, dismissal is an exhaustive `match` and
/// a new variant cannot be forgotten.
#[derive(Default)]
enum Overlay {
    #[default]
    None,
    /// Right-click menu: which instance, where to draw it, and whether its
    /// 电源 flyout (启动/停止/重启) is open — a sub-state of this menu, not a
    /// peer of it.
    ContextMenu {
        id: VmId,
        at: gpui::Point<gpui::Pixels>,
        power_menu_open: bool,
    },
    /// Details dialog: the instance, and its data once it has loaded.
    Details {
        id: VmId,
        data: Box<Option<incus::VmDetails>>,
    },
    /// Rename dialog: the instance being renamed and the name being typed.
    Rename {
        id: VmId,
        draft: String,
    },
    /// Quick-open palette (⌘P).
    Palette(Palette),
    /// The sidebar header's remote list.
    RemoteSwitcher(gpui::Pixels),
    ProfileMenu {
        target: Resource,
        at: gpui::Point<gpui::Pixels>,
    },
    Tools(Box<ui::Tools>),
    Fullscreen(ui::FullscreenMenu),
    Remotes(Box<ui::RemoteManager>),
    Direct(Box<ui::DirectDialog>),
}

impl Overlay {
    fn palette(&self) -> Option<&Palette> {
        match self {
            Overlay::Palette(palette) => Some(palette),
            _ => None,
        }
    }

    fn palette_mut(&mut self) -> Option<&mut Palette> {
        match self {
            Overlay::Palette(palette) => Some(palette),
            _ => None,
        }
    }
}

/// Pointer events are delivered against the last painted pane. A newer
/// session or resolution may already be waiting for its first paint.
#[derive(Clone, Copy)]
struct ConsoleLayout {
    bounds: Bounds<gpui::Pixels>,
    serial: u64,
    frame_size: Option<(u32, u32)>,
    screen: Option<session::Screen>,
}

fn guest_position(
    bounds: Bounds<gpui::Pixels>,
    (fw, fh): (u32, u32),
    point: gpui::Point<gpui::Pixels>,
) -> Option<(i32, i32)> {
    let (bw, bh) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    if bw <= 0.0 || bh <= 0.0 || fw == 0 || fh == 0 {
        return None;
    }
    let scale = (bw / fw as f32).min(bh / fh as f32);
    let x = (f32::from(point.x - bounds.origin.x) - (bw - fw as f32 * scale) / 2.0) / scale;
    let y = (f32::from(point.y - bounds.origin.y) - (bh - fh as f32 * scale) / 2.0) / scale;
    ((0.0..fw as f32).contains(&x) && (0.0..fh as f32).contains(&y)).then_some((x as i32, y as i32))
}

struct Pending {
    id: Resource,
    serial: u64,
    abort: tokio::task::AbortHandle,
}

/// The selected Incus inventory and its refresh generation. Live
/// sessions belong to the workspace and outlive inventory switches.
struct IncusProvider {
    remote: Result<Arc<Remote>, String>,
    refreshing: bool,
    refresh_again: bool,
    changing: HashSet<(SharedString, VmId)>,
    details_seq: u64,
    vms: Vec<Vm>,
    collapsed: Vec<SharedString>,
    /// `vms` grouped by project and filtered, cached because `render` runs on
    /// every delivered video frame while this only changes on a refresh or a
    /// filter edit.
    grouped: Vec<inventory::Group>,
    /// Remotes read from the `incus` CLI's own `config.yml` (only the ones
    /// that are actual Incus servers, not plain image servers).
    remotes: Vec<incus_remote::Entry>,
    /// Which remote is currently active — starts at `config.yml`'s
    /// `default-remote`, changeable from the sidebar header.
    current_remote: SharedString,
    /// Bumped on every remote switch so a still-running event listener from
    /// the previous remote knows to stop instead of reporting events for a
    /// remote that is no longer current.
    remote_epoch: u64,
    /// Cancels the previous remote's event-stream reader. Dropping a tokio
    /// `JoinHandle` only detaches it, so without this an listener parked on a
    /// quiet remote's socket would otherwise outlive the window.
    event_task: Option<tokio::task::AbortHandle>,
}

struct Workspace {
    history: diagnostics::History,
    bindings: shortcuts::Bindings,
    incus: IncusProvider,
    inventory: inventory::Inventory,
    vnc: vnc::VncProvider,
    rdp: rdp::RdpProvider,
    nav: navigation::Navigation,
    next_session: u64,
    wanted: Option<u64>,
    /// Open console tabs, in tab-bar order.
    tabs: Vec<ConsoleTab>,
    split: Option<[u64; 2]>,
    layout: Option<workspace::LayoutFile>,
    tab_scroll: gpui::ScrollHandle,
    reveal_tab: bool,
    /// Which tab is shown; also the target for keyboard and mouse input.
    active: Option<Resource>,
    /// Instances currently being connected, shown as pending tabs so a click
    /// gives immediate feedback.
    connecting: Vec<Pending>,
    filter: String,
    /// Status-bar messages, oldest first.
    messages: Vec<Message>,
    /// Hands each message a distinct identity, so an expiry timer clears the
    /// message it was started for and not a later one that happens to read
    /// the same.
    next_message_id: u64,
    sidebar_visible: bool,
    fullscreen: ui::Fullscreen,
    screenshot_task: Option<Screenshot>,
    // Tracks pending confirmation sheets separately from active transfers.
    // Native sheets may briefly take focus while a request remains valid.
    paste_request: u64,
    clipboard_generation: u64,
    clipboard_progress: Option<rdp_clipboard::Progress>,
    clipboard_files: Option<rdp_clipboard::Staged>,
    /// Modifier state last forwarded to the guest, so releases can be sent as
    /// their own transitions.
    held_modifiers: gpui::Modifiers,
    /// Host Caps Lock LED state last seen, so a flip can be forwarded as a
    /// single tap (Caps Lock arrives as a level in `ModifiersChangedEvent`,
    /// not as its own key-down/up pair).
    held_capslock: bool,
    /// Only release keys/buttons actually sent to the current guest.
    pressed_keys: HashSet<u32>,
    pressed_buttons: HashSet<i32>,
    /// Tab groups (by project) the user folded away.
    collapsed_groups: Vec<SharedString>,
    /// Whichever menu or dialog is up, if any.
    overlay: Overlay,
    rename_focus: gpui::FocusHandle,
    palette_focus: gpui::FocusHandle,
    /// Frames whose GPU texture must not be destroyed yet.
    ///
    /// `Window::drop_image` destroys the atlas texture immediately, with no
    /// fence — safe on Metal, which keeps resources alive until the command
    /// buffer finishes, but on Vulkan it frees memory the GPU may still be
    /// reading for the frame in flight. That faults the device, and gpui's
    /// renderer then spins forever in `while !wait_for(...) {}`, wedging the
    /// whole window. Holding each retired frame for a few repaints guarantees
    /// its last use has completed.
    retired_frames: std::collections::VecDeque<(u64, Arc<RenderImage>)>,
    /// Repaint counter the retirement queue is measured against.
    render_seq: u64,
    console_layout: std::rc::Rc<std::cell::Cell<Option<ConsoleLayout>>>,
    console_focus: gpui::FocusHandle,
    filter_focus: gpui::FocusHandle,
    host_layout: scancode::HostLayout,
    remote_focus: gpui::FocusHandle,
}

impl Drop for Workspace {
    fn drop(&mut self) {
        if let Some(task) = self.incus.event_task.take() {
            task.abort();
        }
        for pending in self.connecting.drain(..) {
            pending.abort.abort();
        }
    }
}

impl Workspace {
    fn new(
        cx: &mut Context<Self>,
        name: String,
        remote: Result<Arc<Remote>, String>,
        remotes: Vec<incus_remote::Entry>,
        host_layout: scancode::HostLayout,
    ) -> Self {
        Self {
            history: Default::default(),
            bindings: Default::default(),
            inventory: Default::default(),
            incus: IncusProvider {
                remote,
                refreshing: false,
                refresh_again: false,
                changing: HashSet::new(),
                details_seq: 0,
                vms: Vec::new(),
                collapsed: Vec::new(),
                grouped: Vec::new(),
                remotes,
                current_remote: name.into(),
                remote_epoch: 0,
                event_task: None,
            },
            next_session: 0,
            wanted: None,
            tabs: Vec::new(),
            split: None,
            layout: None,
            tab_scroll: gpui::ScrollHandle::new(),
            reveal_tab: false,
            active: None,
            vnc: Default::default(),
            rdp: Default::default(),
            nav: Default::default(),
            connecting: Vec::new(),
            filter: String::new(),
            messages: Vec::new(),
            next_message_id: 0,
            sidebar_visible: true,
            fullscreen: Default::default(),
            screenshot_task: None,
            paste_request: 0,
            clipboard_generation: 0,
            clipboard_progress: None,
            clipboard_files: None,
            held_modifiers: gpui::Modifiers::default(),
            held_capslock: false,
            pressed_keys: HashSet::new(),
            pressed_buttons: HashSet::new(),
            collapsed_groups: Vec::new(),
            overlay: Overlay::None,
            rename_focus: cx.focus_handle(),
            palette_focus: cx.focus_handle(),
            retired_frames: std::collections::VecDeque::new(),
            render_seq: 0,
            console_layout: Default::default(),
            console_focus: cx.focus_handle(),
            filter_focus: cx.focus_handle(),
            host_layout,
            remote_focus: cx.focus_handle(),
        }
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.incus.refreshing {
            self.incus.refresh_again = true;
            return;
        }
        let remote = match self.incus.remote.clone() {
            Ok(remote) => remote,
            Err(msg) => {
                self.apply_list(self.incus.remote_epoch, Err(msg));
                cx.notify();
                return;
            }
        };
        self.incus.refreshing = true;
        let epoch = self.incus.remote_epoch;
        cx.spawn_in(window, async move |this, cx| {
            let result = crate::session::runtime()
                .spawn(async move { incus::list_vms(&remote).await })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            this.update_in(cx, |state, window, cx| {
                if !state.apply_list(epoch, result) {
                    return;
                }
                if std::mem::take(&mut state.incus.refresh_again) {
                    state.refresh(window, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn apply_list(&mut self, epoch: u64, result: Result<Vec<Vm>, String>) -> bool {
        if self.incus.remote_epoch != epoch {
            return false;
        }
        self.incus.refreshing = false;
        self.messages.retain(|m| m.severity != Severity::ListError);
        match result {
            Ok(vms) => self.set_vms(vms),
            Err(msg) => {
                let text = if self.inventory.all {
                    format!("{} · {msg}", self.incus.current_remote)
                } else {
                    msg
                };
                self.push_message(text.into(), Severity::ListError);
            }
        }
        true
    }

    /// Change the window only. The CLI default is managed separately.
    fn switch_remote(&mut self, name: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_overlay(window);
        cx.notify();
        if self.incus.current_remote == name && self.incus.remote.is_ok() {
            self.show_inventory(false, cx);
            return;
        }
        let remote = match self.configured_remote(&name) {
            Ok(remote) => remote,
            Err(msg) => {
                self.report_error(msg);
                return;
            }
        };
        self.show_inventory(false, cx);
        self.activate_remote(name, Ok(remote), window, cx);
    }

    fn activate_remote(
        &mut self,
        name: SharedString,
        remote: Result<Arc<Remote>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.release_input();
        if let Some(task) = self.incus.event_task.take() {
            task.abort();
        }
        self.incus.remote = remote;
        self.incus.refreshing = false;
        self.incus.refresh_again = false;

        if !self.inventory.all {
            self.incus.collapsed.clear();
        }

        self.incus.vms.clear();
        self.messages.retain(|m| m.severity != Severity::ListError);
        self.incus.current_remote = name;
        self.regroup();
        self.incus.remote_epoch += 1;
        self.refresh(window, cx);
        self.start_event_listener(window, cx);
        cx.notify();
    }

    /// Keep the list fresh without the user having to press anything: an
    /// instance changing anywhere (created, started, stopped, deleted,
    /// renamed, ...) pushes a refresh over the daemon's own event stream, so
    /// the status dots do not lag a change made outside inm.
    /// `instance-created` additionally surfaces a status-bar notice, since
    /// that one is easy to otherwise miss in a scrolling list.
    ///
    /// [`start_refresh_watchdog`] still runs underneath: the event stream is
    /// the fast path, not the only one.
    fn start_event_listener(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let epoch = self.incus.remote_epoch;
        let Ok(remote) = self.incus.remote.clone() else {
            return;
        };
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<ListChange>();

        // The websocket read loop lives entirely on the tokio runtime — same
        // split as the SPICE frame pump in `spice_session`, since gpui's own
        // executor cannot poll a tokio I/O type directly.
        let task = crate::session::runtime().spawn(async move {
            let mut backoff = EVENT_RECONNECT_BACKOFF;
            loop {
                // A failure to connect is not reported here: the watchdog
                // poll is what surfaces a daemon that cannot be reached.
                if let Ok(mut ws) = incus::events_websocket(&remote).await {
                    let connected_at = tokio::time::Instant::now();
                    // Whatever happened while the stream was down was missed
                    // outright, so a fresh connection starts by re-reading
                    // the list rather than trusting what is on screen and
                    // waiting for the next event.
                    if tx.unbounded_send(ListChange::Resync).is_err() {
                        return;
                    }
                    while let Some(event) = incus::next_instance_event(&mut ws).await {
                        if tx.unbounded_send(ListChange::Event(event)).is_err() {
                            return;
                        }
                    }
                    // A stream that stayed up is a working one, however it
                    // ended; only a connection that collapses immediately
                    // should slow the next attempt down.
                    if connected_at.elapsed() >= EVENT_HEALTHY_AFTER {
                        backoff = EVENT_RECONNECT_BACKOFF;
                    }
                }
                // Without this, a daemon that accepts the upgrade and then
                // drops the stream would have inm re-reading the whole list
                // every few seconds, harder than the poll this replaced.
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(EVENT_RECONNECT_BACKOFF_MAX);
            }
        });
        // Replaces (and cancels) whichever remote's listener was running.
        if let Some(previous) = self.incus.event_task.replace(task.abort_handle()) {
            previous.abort();
        }

        cx.spawn_in(window, async move |this, cx| {
            use futures::StreamExt;
            while let Some(change) = rx.next().await {
                let alive = this
                    .update_in(cx, |state, window, cx| {
                        // A newer listener has since taken over for a
                        // different remote; let this one die quietly.
                        if state.incus.remote_epoch != epoch {
                            return false;
                        }
                        if let ListChange::Event(event) = &change
                            && event.action == "instance-created"
                        {
                            state.report_notice(
                                format!("已创建虚拟机 {}/{}", event.id.project, event.id.name),
                                NOTICE_LIFETIME,
                                window,
                                cx,
                            );
                        }
                        state.refresh(window, cx);
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    /// A slow poll underneath the event stream.
    ///
    /// Not redundant with it: a websocket can stop delivering without ever
    /// erroring, and while [`incus::next_instance_event`] now pings to catch
    /// that, the daemon can also be unreachable, mid-restart, or too old to
    /// serve the endpoint at all. This is the path that both recovers the
    /// list and surfaces *why* it is stale, so a broken event stream degrades
    /// to the old polling behaviour instead of to a frozen sidebar.
    fn start_refresh_watchdog(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(WATCHDOG_INTERVAL).await;
                let alive = this
                    .update_in(cx, |state, window, cx| state.refresh_inventory(window, cx))
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    /// Only list errors are cleared by background refreshes.
    fn report_error(&mut self, text: impl Into<SharedString>) {
        self.push_message(text.into(), Severity::Error);
    }

    /// Show something that happened, and take it down again after `delay`.
    fn report_notice(
        &mut self,
        text: impl Into<SharedString>,
        delay: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.push_message(text.into(), Severity::Notice);
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |state, cx| {
                // By id, not by text: two identical notices are still two
                // messages, and the first one's timer must not take the
                // second one down early.
                state.messages.retain(|m| m.id != id);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn push_message(&mut self, text: SharedString, severity: Severity) -> u64 {
        let id = self.next_message_id;
        self.next_message_id += 1;
        self.messages.push(Message { id, text, severity });
        // Oldest out first; the newest is the one the user is waiting on.
        if self.messages.len() > MAX_MESSAGES {
            self.messages.remove(0);
        }
        id
    }

    fn clear_errors(&mut self) {
        self.messages.retain(|m| m.severity != Severity::Error);
    }

    fn set_active(&mut self, id: Option<Resource>) {
        self.wanted = None;
        if self.active != id {
            self.release_input();
            if let Some(tab) = self.active_tab_mut()
                && tab.monitor.detached()
            {
                tab.monitor = tab.default_monitor();
            }
        }
        let previous = self.active_tab().map(|tab| tab.serial);
        self.reveal_tab = true;
        self.active = id;
        if let Some(mut pair) = self.split {
            self.split = self.active_tab().map(|t| {
                if !pair.contains(&t.serial) {
                    pair[usize::from(previous == Some(pair[1]))] = t.serial;
                }
                pair
            });
        }
        self.refresh_visibility();
    }

    fn visible(&self, tab: &ConsoleTab) -> bool {
        self.active.as_ref() == Some(&tab.id) || self.split.is_some_and(|p| p.contains(&tab.serial))
    }

    fn refresh_visibility(&self) {
        for tab in &self.tabs {
            let visible = self.visible(tab);
            if !visible && let Some(resize) = tab.rdp.as_ref().and_then(|c| c.resize.as_ref()) {
                resize.send_replace(None);
            }
            tab.handle.set_visible(visible);
        }
    }

    /// Close whatever overlay is up. Returns whether something closed.
    ///
    /// Exhaustive on purpose: the old six-field version was missing the
    /// remote switcher, so Escape closed everything except that one menu.
    fn dismiss_overlay(&mut self, window: &mut Window) -> bool {
        match std::mem::take(&mut self.overlay) {
            Overlay::None => false,
            // Menus dismiss without disturbing focus; dialogs took it, so
            // they hand it back to the console.
            Overlay::ContextMenu { .. }
            | Overlay::ProfileMenu { .. }
            | Overlay::RemoteSwitcher(_) => true,
            Overlay::Fullscreen(_) => {
                self.fullscreen.hide();
                true
            }
            Overlay::Tools(_)
            | Overlay::Direct(_)
            | Overlay::Remotes(_)
            | Overlay::Details { .. }
            | Overlay::Rename { .. }
            | Overlay::Palette(_) => {
                window.focus(&self.console_focus);
                true
            }
        }
    }

    fn begin_rename(&mut self, id: VmId, window: &mut Window, cx: &mut Context<Self>) {
        self.release_input();
        self.overlay = Overlay::Rename {
            draft: id.name.to_string(),
            id,
        };
        window.focus(&self.rename_focus);
        cx.notify();
    }

    fn handle_rename_key(
        &mut self,
        keystroke: &gpui::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Overlay::Rename { id, draft } = &mut self.overlay else {
            return;
        };
        match keystroke.key.as_str() {
            "escape" => {
                self.overlay = Overlay::None;
                window.focus(&self.console_focus);
            }
            "backspace" => {
                draft.pop();
            }
            "enter" => {
                let (id, name) = (id.clone(), draft.trim().to_string());
                if name.is_empty() || name == id.name.as_ref() {
                    self.overlay = Overlay::None;
                    window.focus(&self.console_focus);
                } else {
                    self.commit_rename(id, name, window, cx);
                }
            }
            _ => {
                if let Some(ch) = keystroke.key_char.as_ref()
                    && ch.chars().all(|c| !c.is_control())
                {
                    draft.push_str(ch);
                }
            }
        }
        cx.notify();
    }

    fn commit_rename(
        &mut self,
        id: VmId,
        new_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlay = Overlay::None;
        window.focus(&self.console_focus);
        cx.notify();

        let Ok(remote) = self.incus.remote.clone() else {
            return;
        };
        let epoch = self.incus.remote_epoch;
        let target_key = (self.incus.current_remote.clone(), id.clone());
        if !self.incus.changing.insert(target_key.clone()) {
            return;
        }
        let bookmark = self.vm_key(&target_key.0, &id);
        cx.spawn_in(window, async move |this, cx| {
            let (target, name) = (id.clone(), new_name.clone());
            let result = crate::session::runtime()
                .spawn(async move { incus::rename(&remote, &target, &name).await })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            this.update_in(cx, |state, window, cx| {
                if result.is_ok()
                    && let Some(key) = bookmark
                {
                    state.record_activity(navigation::Change::RenameVm(key, new_name), cx);
                }
                state.finish_vm_action(target_key, epoch, result, window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn show_details(&mut self, id: VmId, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(remote) = self.incus.remote.clone() else {
            return;
        };
        let epoch = self.incus.remote_epoch;
        self.incus.details_seq += 1;
        let seq = self.incus.details_seq;
        self.release_input();
        self.overlay = Overlay::Details {
            id: id.clone(),
            data: Box::new(None),
        };
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let fetch_id = id.clone();
            let result = crate::session::runtime()
                .spawn(async move { incus::details(&remote, &fetch_id).await })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            this.update(cx, |state, cx| {
                if state.incus.remote_epoch != epoch || state.incus.details_seq != seq {
                    return;
                }
                // Only act if the dialog is still showing this VM — the user
                // may have closed it or opened another meanwhile, and a slow
                // failure for VM A must not close the dialog they have since
                // opened for VM B.
                let showing_this_vm =
                    matches!(&state.overlay, Overlay::Details { id: shown, .. } if shown == &id);
                if !showing_this_vm {
                    return;
                }
                match result {
                    Ok(details) => {
                        state.overlay = Overlay::Details {
                            id: id.clone(),
                            data: Box::new(Some(details)),
                        };
                    }
                    Err(msg) => {
                        state.overlay = Overlay::None;
                        state.report_error(msg);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Hand a frame over for delayed destruction.
    fn retire_frame(&mut self, frame: Arc<RenderImage>) {
        self.retired_frames.push_back((self.render_seq, frame));
    }

    /// Destroy the textures of frames that can no longer be in flight.
    fn release_retired_frames(&mut self, window: &mut Window) {
        // Two completed repaints after a frame's last use is comfortably past
        // anything the renderer can still hold: it waits for the previous
        // frame's fence before recording the next one.
        const KEEP_FOR_REPAINTS: u64 = 2;
        while let Some((seq, _)) = self.retired_frames.front() {
            if self.render_seq.saturating_sub(*seq) < KEEP_FOR_REPAINTS {
                break;
            }
            if let Some((_, frame)) = self.retired_frames.pop_front() {
                let _ = window.drop_image(frame);
            }
        }
    }

    fn active_tab(&self) -> Option<&ConsoleTab> {
        let active = self.active.as_ref()?;
        self.tabs.iter().find(|t| &t.id == active)
    }

    fn active_tab_mut(&mut self) -> Option<&mut ConsoleTab> {
        let active = self.active.clone()?;
        self.tabs.iter_mut().find(|t| t.id == active)
    }

    fn is_open(&self, id: &Resource) -> bool {
        self.tabs.iter().any(|t| &t.id == id)
    }

    fn end_session(&mut self, serial: u64) -> bool {
        let Some(tab) = self.tabs.iter().find(|t| t.serial == serial) else {
            return false;
        };
        if tab.disconnected.is_some() {
            return false;
        }
        self.history.log(serial, &tab.id, "连接已断开");
        let reason = tab
            .handle
            .failure()
            .unwrap_or_else(|| "控制台连接已断开".into());
        let id = tab.id.clone();
        if matches!(id, Resource::Rdp(_) | Resource::Vnc(_)) {
            if self.active.as_ref() == Some(&id) {
                self.release_input()
            }
            let tab = self
                .tabs
                .iter_mut()
                .find(|tab| tab.serial == serial)
                .unwrap();
            tab.challenge = None;
            tab.rdp = None;
            tab.monitor = Default::default();
            tab.dual_confirmed = false;
            tab.vnc_screens = None;
            tab.quality = Default::default();
            tab.reconnecting = None;
            tab.disconnected = Some(reason);
            if let Some(frame) = tab.frame.take() {
                self.retire_frame(frame)
            }
            return true;
        }
        self.close_tab(&id);
        self.report_error(format!("{}：{reason}", id.name()));
        true
    }

    fn close_tab(&mut self, id: &Resource) {
        if let Some(pos) = self.tabs.iter().position(|t| &t.id == id) {
            if self.active.as_ref() == Some(id) {
                self.release_input();
            }
            let mut tab = self.tabs.remove(pos);
            if !tab.restored && tab.disconnected.is_none() {
                self.history.log(tab.serial, &tab.id, "已关闭标签");
            }
            if tab.restored
                && let Some(pending) = self.connecting.iter().find(|p| &p.id == id)
            {
                self.cancel_pending(pending.serial);
            }
            let survivor = self.split.filter(|p| p.contains(&tab.serial)).map(|pair| {
                self.split = None;
                pair[usize::from(pair[0] == tab.serial)]
            });
            // Same reason the frame pump retires images: the atlas slot has to
            // be released explicitly, but only once the GPU can no longer be
            // reading it.
            if let Some(frame) = tab.frame.take() {
                self.retire_frame(frame);
            }
            tab.handle.stop();
            if self.active.as_ref() == Some(id) {
                // Fall back to the neighbour that took its place.
                let next = survivor
                    .and_then(|serial| self.tabs.iter().find(|t| t.serial == serial))
                    .or_else(|| self.tabs.get(pos))
                    .or_else(|| self.tabs.last())
                    .map(|t| t.id.clone());
                self.set_active(next);
            }
        }
    }

    /// Bring an already-open tab to the front.
    ///
    /// Unlike `open_or_focus` this can never connect anything: the tab bar
    /// only ever draws tabs that exist, so a click on one that has since been
    /// closed (the close button and the row itself sit on the same pixel) must
    /// do nothing rather than reopen the console.
    fn focus_tab(&mut self, id: &Resource, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_open(id) {
            return;
        }
        self.clear_errors();
        window.focus(&self.console_focus);
        self.set_active(Some(id.clone()));
        cx.notify();
    }

    /// Open `id` in a tab, or just switch to it when it is already connected.
    fn open_or_focus(&mut self, id: VmId, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_errors();
        window.focus(&self.console_focus);

        let id = self.incus_resource(&id);
        if self.is_open(&id) {
            self.set_active(Some(id));
            if self.active_tab().is_some_and(|t| t.restored) {
                self.connect_restored_incus(window, cx);
            }
            cx.notify();
            return;
        }
        if let Some(pending) = self.connecting.iter().find(|p| p.id == id) {
            self.wanted = Some(pending.serial);
            return;
        }
        let Ok(remote) = self.incus.remote.clone() else {
            return;
        };
        self.next_session += 1;
        self.wanted = Some(self.next_session);
        self.connect_console(remote, id, self.next_session, false, window, cx);
    }

    fn cancel_pending(&mut self, serial: u64) {
        if let Some(pos) = self.connecting.iter().position(|p| p.serial == serial) {
            self.connecting.remove(pos).abort.abort();
        }
        if self.wanted == Some(serial) {
            self.wanted = None;
        }
    }

    fn attach_console(&mut self, serial: u64, id: Resource, handle: session::ConsoleHandle) {
        let restored = self
            .tabs
            .iter()
            .find(|t| t.restored && t.id == id)
            .map(|t| t.serial);
        self.attach_or_replace_console(serial, id, handle, restored);
    }

    fn attach_or_replace_console(
        &mut self,
        serial: u64,
        id: Resource,
        handle: session::ConsoleHandle,
        retry: Option<u64>,
    ) {
        let tab = ConsoleTab {
            frames: Default::default(),
            last_audio: None,
            started: std::time::Instant::now(),
            serial,
            id: id.clone(),
            handle,
            frame: None,
            challenge: None,
            rdp: None,
            monitor: Default::default(),
            dual_confirmed: false,
            vnc_screens: None,
            fullscreen_size: None,
            hidpi: false,
            restored: false,
            disconnected: None,
            reconnecting: None,
            received_frame: false,
            quality: Default::default(),
            scroll_remainder: 0.0,
            horizontal_remainder: 0.0,
        };
        // Keep a project's tabs adjacent so groups stay
        // contiguous, the way Chrome moves a tab into its
        // group rather than leaving it stranded.
        let previous = retry.and_then(|old| {
            self.tabs
                .iter()
                .position(|t| t.serial == old && t.disconnected.is_some())
        });
        let mut slot = None;
        if let Some(index) = previous {
            // end_session already retired the frame and released input.
            // Avoid activating a neighbouring tab for a single update.
            let old = self.tabs.remove(index);
            if let Some(pair) = &mut self.split {
                for pane in pair.iter_mut().filter(|s| **s == old.serial) {
                    *pane = serial;
                }
            }
            if old.id.group() == id.group() {
                slot = Some(index);
            }
            old.handle.stop();
        }
        let index = slot.unwrap_or_else(|| {
            self.tabs
                .iter()
                .rposition(|t| t.id.group() == id.group())
                .map_or(self.tabs.len(), |last| last + 1)
        });
        self.tabs.insert(index, tab);
        // The user may now be typing into a dialog or have selected a different tab.
        if self.wanted == Some(serial) || self.active.is_none() {
            let wanted = self.wanted;
            self.set_active(Some(id));
            if wanted != Some(serial) {
                self.wanted = wanted;
            }
        } else if let Some(tab) = self.tabs.iter().find(|t| t.serial == serial) {
            tab.handle.set_visible(self.visible(tab));
        }
    }

    fn watch_frames<F: Into<session::ConsoleFrame> + 'static>(
        &self,
        serial: u64,
        mut frames: futures::channel::mpsc::UnboundedReceiver<F>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            use futures::StreamExt;
            while let Some(mut image) = frames.next().await {
                // Only the newest frame is worth painting; uploading
                // every queued one just burns GPU time to show images
                // that are already stale.
                #[allow(deprecated)]
                // try_recv returns Result<T, _>; this needs "is one ready?"
                while let Ok(Some(newer)) = frames.try_next() {
                    image = newer;
                }

                let still_open = this
                    .update(cx, |state, cx| {
                        let Some(index) = state.tabs.iter().position(|t| t.serial == serial) else {
                            return false;
                        };
                        let session::ConsoleFrame { image, screens } = image.into();
                        if state.tabs[index].vnc_screens != screens {
                            if state.active.as_ref() == Some(&state.tabs[index].id) {
                                state.release_input();
                                state.console_layout.set(None);
                            }
                            let tab = &mut state.tabs[index];
                            tab.vnc_screens = screens;
                            tab.monitor = tab.default_monitor();
                        }
                        let tab = &mut state.tabs[index];
                        let first = !std::mem::replace(&mut tab.received_frame, true);
                        let visit = first.then(|| tab.id.clone());
                        if first {
                            state.history.log(serial, &tab.id, "已收到首帧");
                        }
                        tab.frames.delivered();
                        let previous = tab.frame.replace(image);
                        if let Some(id) = visit {
                            state.record_console_frame(id, cx);
                        }
                        // Each frame is a distinct RenderImage, so its
                        // atlas entry must be released explicitly or the
                        // sprite atlas grows without bound — but not
                        // before the GPU is done with it.
                        if let Some(previous) = previous {
                            state.retire_frame(previous);
                        }
                        // Unconditionally, even for a tab that is not on
                        // screen. This used to be guarded on the tab
                        // being active, to keep a background tab from
                        // forcing repaints — but a background tab does
                        // not produce frames in the first place
                        // (`set_visible(false)` stops the conversion),
                        // so the guard bought nothing and cost a lost
                        // wakeup: `frame_in_flight` is cleared *only* by
                        // `render`, `render` runs only on a notify, and
                        // a frame that arrived without one left the flag
                        // stuck, so the producer never built another.
                        // That is the black console that came back the
                        // moment you switched tabs.
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !still_open {
                    break;
                }
            }

            // The stream ends both when close_tab() already tore the
            // console down (expected — the tab is gone by now, do
            // nothing) and when the connection dropped out from under
            // a still-open tab (unexpected — say so, instead of
            // leaving a frozen console with no explanation).
            this.update(cx, |state, cx| {
                if state.end_session(serial) {
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn connect_console(
        &mut self,
        remote: Arc<Remote>,
        id: Resource,
        serial: u64,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Resource::Incus { vm, .. } = &id else {
            return;
        };
        let task = session::runtime().spawn(spice_session::start_console(
            remote.clone(),
            vm.clone(),
            force,
        ));
        self.connecting.retain(|p| p.serial != serial);
        self.reveal_tab = true;
        self.history.log(
            serial,
            &id,
            if force {
                "正在接管控制台"
            } else {
                "开始连接"
            },
        );
        self.connecting.push(Pending {
            id: id.clone(),
            serial,
            abort: task.abort_handle(),
        });
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = match task.await {
                Ok(r) => r,
                Err(join_err) => Err(spice_session::StartError::Message(join_err.to_string())),
            };

            // A cancelled or replaced attempt must never present a takeover prompt.
            if !this
                .update(cx, |state, _| {
                    state.connecting.iter().any(|p| p.serial == serial)
                })
                .unwrap_or(false)
            {
                return;
            }
            match result {
                Ok((handle, frames)) => {
                    this.update(cx, |state, cx| {
                        let Some(pos) = state.connecting.iter().position(|p| p.serial == serial)
                        else {
                            return;
                        };
                        let id = state.connecting.remove(pos).id;
                        state.attach_console(serial, id, handle);
                        state.watch_frames(serial, frames, cx);
                        cx.notify();
                    })
                    .ok();
                }
                Err(spice_session::StartError::AlreadyConnected) => {
                    let answer = cx.prompt(
                        PromptLevel::Warning,
                        &spice_session::StartError::AlreadyConnected.message(),
                        Some(&format!(
                            "{}/{} 已有会话，是否强制接管？",
                            id.group(),
                            id.name()
                        )),
                        &["取消", "强制接管"],
                    );
                    let take_over = matches!(answer.await, Ok(1));
                    this.update_in(cx, |state, window, cx| {
                        let Some(pending) = state.connecting.iter().find(|p| p.serial == serial)
                        else {
                            return;
                        };
                        if take_over && !force {
                            let id = pending.id.clone();
                            state.connect_console(remote, id, serial, true, window, cx);
                        } else {
                            state.cancel_pending(serial);
                            if force {
                                state.report_error("强制接管失败");
                            }
                        }
                        cx.notify();
                    })
                    .ok();
                }
                Err(err) => {
                    this.update(cx, |state, cx| {
                        state.cancel_pending(serial);
                        state.history.log(serial, &id, "连接失败");
                        state.report_error(err.message());
                        cx.notify();
                    })
                    .ok();
                }
            }
        })
        .detach();
    }

    /// Run one power action against an instance, then re-read the list.
    ///
    /// Stopping (or restarting) a VM with an open console tab drops that
    /// tab's SPICE connection out from under it; the frame stream ending
    /// unexpectedly is exactly what the "disconnected" handling in
    /// `connect_console` already surfaces to the user, so there is nothing
    /// extra to do here for that case.
    fn power_action(
        &mut self,
        id: VmId,
        action: PowerAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(remote) = self.incus.remote.clone() else {
            return;
        };
        let epoch = self.incus.remote_epoch;
        let target_key = (self.incus.current_remote.clone(), id.clone());
        if !self.incus.changing.insert(target_key.clone()) {
            return;
        }
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let target = id.clone();
            let result = crate::session::runtime()
                .spawn(async move { action.run(&remote, &target).await })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            this.update_in(cx, |state, window, cx| {
                state.finish_vm_action(target_key, epoch, result, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Map a window-space mouse position onto guest coordinates. The image is
    /// letterboxed (object-fit: contain), so undo that centering and scaling.
    fn send_mouse_motion(&self, position: gpui::Point<gpui::Pixels>) -> bool {
        if !matches!(self.overlay, Overlay::None) {
            return false;
        }
        let Some(tab) = self.active_tab() else {
            return false;
        };
        if tab.challenge.is_some() {
            return false;
        }
        let Some(screen) = tab.screen() else {
            return false;
        };
        let Some(layout) = self.console_layout.get() else {
            return false;
        };
        if layout.serial != tab.serial
            || layout.frame_size != tab.frame_size()
            || layout.screen != Some(screen)
        {
            return false;
        }
        let Some((x, y)) = screen.position(layout.bounds, position) else {
            return false;
        };
        tab.handle.send_input(InputEvent::MouseMotion { x, y });
        true
    }

    fn send_mouse_button(&mut self, button: i32, pressed: bool) {
        if pressed {
            self.pressed_buttons.insert(button);
        } else if !self.pressed_buttons.remove(&button) {
            return;
        }
        if let Some(tab) = self.active_tab() {
            tab.handle
                .send_input(InputEvent::MouseButton { button, pressed });
        }
    }

    fn cancel_clipboard(&mut self) {
        self.clipboard_progress = None;
        self.clipboard_generation = self.clipboard_generation.wrapping_add(1);
        if let Some(control) = self.active_tab().and_then(|tab| tab.rdp.as_ref()) {
            control.clipboard.cancel();
        }
    }

    fn invalidate_paste(&mut self) {
        self.paste_request = self.paste_request.wrapping_add(1);
    }

    fn release_input(&mut self) {
        self.invalidate_paste();
        self.release_on_blur();
    }

    // Only a temporary loss of native focus may preserve a confirmation.
    // Session changes, explicit commands and wake must invalidate it.
    fn release_on_blur(&mut self) {
        self.cancel_clipboard();
        let keys = std::mem::take(&mut self.pressed_keys);
        let buttons = std::mem::take(&mut self.pressed_buttons);
        if let Some(tab) = self.active_tab() {
            for code in keys {
                tab.handle.send_input(InputEvent::KeyRelease(code));
            }
            for button in buttons {
                tab.handle.send_input(InputEvent::MouseButton {
                    button,
                    pressed: false,
                });
            }
        }
    }

    /// SPICE carries the wheel as discrete button-4/5 clicks, not a
    /// continuous delta, so accumulate movement and emit whole notches.
    fn send_mouse_scroll(&mut self, event: &gpui::ScrollWheelEvent) {
        let (horizontal, lines) = match event.delta {
            gpui::ScrollDelta::Pixels(delta) => (
                -f32::from(delta.x) / SCROLL_NOTCH,
                f32::from(delta.y) / SCROLL_NOTCH,
            ),
            gpui::ScrollDelta::Lines(delta) => (
                -delta.x / SCROLL_LINES_PER_NOTCH,
                delta.y / SCROLL_LINES_PER_NOTCH,
            ),
        };
        if !horizontal.is_finite() || !lines.is_finite() {
            return;
        }

        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        if tab.rdp.is_some() || matches!(tab.id, Resource::Vnc(_)) {
            tab.horizontal_remainder += horizontal;
            let ticks = tab.horizontal_remainder.trunc();
            tab.horizontal_remainder -= ticks;
            for _ in 0..(ticks.abs() as u32).min(10) {
                tab.handle
                    .send_input(InputEvent::HorizontalScroll { right: ticks > 0. });
            }
        }
        tab.scroll_remainder += lines;
        let notches = tab.scroll_remainder.trunc();
        tab.scroll_remainder -= notches;

        let button = if notches > 0.0 {
            SPICE_BUTTON_WHEEL_UP
        } else {
            SPICE_BUTTON_WHEEL_DOWN
        };
        // Cap so a single huge trackpad flick cannot flood the guest.
        for _ in 0..(notches.abs() as u32).min(10) {
            tab.handle.send_input(InputEvent::MouseScroll { button });
        }
    }

    /// Ctrl+Alt+Del cannot be typed on a Mac keyboard, so offer it explicitly.
    fn send_ctrl_alt_del(&self) {
        let Some(tab) = self.active_tab() else { return };
        if tab.frame.is_some() && tab.challenge.is_none() {
            self.tap_chord(&[0x1d, 0x38, 0xe053]);
        }
    }

    // A synthetic chord must not release a key the user is physically holding.
    fn tap_chord(&self, codes: &[u32]) {
        let Some(tab) = self.active_tab().filter(|t| t.accepts_keys()) else {
            return;
        };
        let keys = codes
            .iter()
            .copied()
            .filter(|code| !self.pressed_keys.contains(code));
        for code in keys.clone() {
            tab.handle.send_input(InputEvent::KeyPress(code));
        }
        for code in keys.rev() {
            tab.handle.send_input(InputEvent::KeyRelease(code));
        }
    }

    fn rdp_shortcut(&self, key: &gpui::Keystroke) -> bool {
        if key.modifiers.alt
            || key.modifiers.control
            || key.modifiers.shift
            || !key.modifiers.platform
            || self
                .active_tab()
                .is_none_or(|t| t.rdp.is_none() || t.frame.is_none() || t.challenge.is_some())
        {
            return false;
        }
        match key.key.as_str() {
            "enter" => self.tap_chord(&[0xe05b]),
            "a" | "s" | "z" | "y" | "x" => {
                if let Some(code) = scancode::scancode_for(&key.key) {
                    self.tap_chord(&[0x1d, code]);
                }
            }
            _ => return false,
        }
        true
    }

    /// Forward one key transition to the guest.
    ///
    /// Modifiers are deliberately *not* bracketed around the key here. gpui
    /// reports modifier presses and releases on a separate event stream
    /// (`ModifiersChanged`), so deriving them from whichever ordinary key
    /// happens to be in flight loses the release whenever the user lets go of
    /// the modifier first — leaving it stuck down in the guest. `sync_modifiers`
    /// owns that state instead.
    fn send_key(&mut self, keystroke: &gpui::Keystroke, pressed: bool) {
        if !matches!(self.overlay, Overlay::None) {
            return;
        }
        let Some(code) = scancode::scancode_for_host(
            keystroke.key.as_str(),
            self.host_layout,
            self.held_modifiers.shift,
        ) else {
            return;
        };
        self.forward_key(code, pressed);
    }

    fn forward_key(&mut self, code: u32, pressed: bool) {
        if !self.active_tab().is_some_and(ConsoleTab::accepts_keys) {
            return;
        }
        if pressed {
            self.pressed_keys.insert(code);
        } else if !self.pressed_keys.remove(&code) {
            return;
        }
        let Some(tab) = self.active_tab() else {
            return;
        };
        tab.handle.send_input(if pressed {
            InputEvent::KeyPress(code)
        } else {
            InputEvent::KeyRelease(code)
        });
    }

    /// Mirror host modifier transitions into the guest.
    ///
    /// Cmd is intentionally never forwarded: it is this app's own modifier, and
    /// sending Super to a Linux guest would pop its overview on every shortcut.
    fn sync_modifiers(&mut self, modifiers: gpui::Modifiers) {
        let before = self.held_modifiers;
        self.held_modifiers = modifiers;

        for (now, was, key) in [
            (modifiers.control, before.control, "control"),
            (modifiers.alt, before.alt, "alt"),
            (modifiers.shift, before.shift, "shift"),
        ] {
            let Some(code) = scancode::scancode_for(key) else {
                continue;
            };
            if now != was {
                self.forward_key(code, now);
            }
        }
    }

    /// Mirror a host Caps Lock toggle into the guest.
    ///
    /// Unlike the other modifiers, Caps Lock is a *level* in gpui's own
    /// `ModifiersChangedEvent` (its LED state), not a press/release pair —
    /// physical hardware toggles it the same way, though: each press sends a
    /// normal make+break scancode, and the keyboard controller's own LED
    /// logic (host and guest alike) is what flips the lock. So on a change,
    /// tap the key rather than trying to hold it down.
    fn sync_capslock(&mut self, capslock: gpui::Capslock) {
        let before = self.held_capslock;
        self.held_capslock = capslock.on;
        if capslock.on == before {
            return;
        }
        if let Some(code) = scancode::scancode_for("capslock") {
            self.tap_chord(&[code]);
        }
    }

    /// App-level shortcuts. Cmd is the modifier because Linux guests almost
    /// never need Super combos, so nothing useful is stolen from them.
    /// Returns true when the key was consumed and must not reach the guest.
    fn handle_shortcut(
        &mut self,
        keystroke: &gpui::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !keystroke.modifiers.platform {
            return false;
        }
        let m = keystroke.modifiers;
        if !m.shift && !m.control && !m.alt {
            if keystroke.key == "," {
                self.open_tools(true, window, cx);
                return true;
            }
            if let Ok(digit @ 1..=9) = keystroke.key.parse::<usize>() {
                if let Some(id) = self.tabs.get(digit - 1).map(|t| t.id.clone()) {
                    self.set_active(Some(id));
                    window.focus(&self.console_focus);
                    cx.notify();
                }
                return true;
            }
        }
        let Some(action) = self.bindings.find(keystroke) else {
            return false;
        };
        match action {
            Shortcut::Fullscreen => self.toggle_fullscreen(window, cx),
            Shortcut::Diagnostics => self.open_tools(false, window, cx),
            Shortcut::Split => self.toggle_split(window, cx),
            Shortcut::Close => {
                if let Some(id) = self.active.clone() {
                    self.close_tab(&id);
                    cx.notify();
                }
            }
            Shortcut::Copy => self.screenshot(Screenshot::Copy, window, cx),
            Shortcut::Save => self.screenshot(Screenshot::Save, window, cx),
            Shortcut::Refresh => self.refresh_inventory(window, cx),
            Shortcut::Sidebar if self.fullscreen.active => self.toggle_toolbar(cx),
            Shortcut::Sidebar => {
                self.sidebar_visible = !self.sidebar_visible;
                cx.notify();
            }
            Shortcut::Search if !self.fullscreen.active => {
                self.sidebar_visible = true;
                window.focus(&self.filter_focus);
                cx.notify();
            }
            Shortcut::Palette | Shortcut::Search => self.open_palette(window, cx),
            Shortcut::New if self.nav.source == navigation::Source::Vnc => {
                self.open_vnc(None, window, cx)
            }
            Shortcut::New => self.open_rdp(None, None, window, cx),
        }
        true
    }

    fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.release_input();
        self.overlay = Overlay::Palette(Palette {
            query: String::new(),
            selected: None,
        });
        self.select_first_match();
        window.focus(&self.palette_focus);
        cx.notify();
    }

    fn select_first_match(&mut self) {
        let first = self.palette_matches().into_iter().next().map(|row| row.id);
        if let Some(palette) = self.overlay.palette_mut() {
            palette.selected = first;
        }
    }

    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = Overlay::None;
        window.focus(&self.console_focus);
        cx.notify();
    }

    /// All providers participate in quick open. Show available targets first.
    fn palette_matches(&self) -> Vec<Choice> {
        let Some(palette) = self.overlay.palette() else {
            return vec![];
        };
        let needle = palette.query.to_lowercase();
        let mut matches: Vec<_> = self
            .matching_vms(&needle)
            .map(|(remote, vm)| Choice {
                id: Resource::Incus {
                    remote: remote.clone(),
                    vm: vm.id.clone(),
                },
                state: Some(vm.state),
            })
            .chain(
                self.rdp
                    .items
                    .iter()
                    .filter(|p| p.matches(&needle))
                    .map(|p| Choice {
                        id: Resource::Rdp(Arc::new(p.clone())),
                        state: None,
                    }),
            )
            .chain(
                self.vnc
                    .items
                    .iter()
                    .filter(|p| p.matches(&needle))
                    .map(|p| Choice {
                        id: Resource::Vnc(Arc::new(p.clone())),
                        state: None,
                    }),
            )
            .collect();
        // Rank before truncating so saved desktops are discoverable even
        // when a large Incus inventory fills all twelve quick-open slots.
        matches.sort_by_cached_key(|row| {
            let exact = !needle.is_empty() && row.id.name().to_lowercase() == needle;
            let key = self.nav_key(&row.id);
            let favorite = key
                .as_ref()
                .is_some_and(|k| self.nav.activity.favorites.contains(k));
            let recent = key.as_ref().and_then(|k| self.nav.activity.recent_index(k));
            (
                !row.available(),
                !exact,
                !favorite,
                recent.unwrap_or(usize::MAX),
            )
        });
        matches.truncate(12);
        matches
    }

    fn open_choice(&mut self, row: &Choice, window: &mut Window, cx: &mut Context<Self>) {
        self.close_palette(window, cx);
        self.open_resource(&row.id, window, cx);
    }
    fn open_resource(&mut self, id: &Resource, window: &mut Window, cx: &mut Context<Self>) {
        match id {
            Resource::Vnc(profile) => self.open_vnc_profile(profile, window, cx),
            Resource::Rdp(profile) => self.open_profile(profile, window, cx),
            Resource::Incus { .. } => self.open_vm_row(id, window, cx),
        }
    }

    fn handle_palette_key(
        &mut self,
        keystroke: &gpui::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cycle = self.bindings.find(keystroke) == Some(Shortcut::Palette);
        let Some(palette) = self.overlay.palette_mut() else {
            return;
        };
        let key = keystroke.key.as_str();
        let m = keystroke.modifiers;
        let modified = m.control || m.platform;
        if !modified && key == "escape" {
            self.close_palette(window, cx);
            return;
        }

        // Only a query edit can change the selection implicitly. In particular
        // an incoming server snapshot must never retarget an Enter press.
        if !cycle && m.control && key == "u" {
            palette.query.clear();
        } else if !modified && key == "backspace" {
            palette.query.pop();
        } else if cycle
            || matches!((modified, key), (false, "up" | "down" | "enter"))
            || (m.control && matches!(key, "p" | "n"))
        {
            let rows = self.palette_matches();
            let Some(palette) = self.overlay.palette_mut() else {
                return;
            };
            let current = palette.position(&rows);
            if !modified && key == "enter" {
                if let Some(i) = current {
                    self.open_choice(&rows[i], window, cx);
                }
                return;
            }
            let last = rows.len().saturating_sub(1);
            let index = match current {
                None => 0,
                Some(i) if cycle && i == last => 0,
                Some(i) if !cycle && matches!(key, "up" | "p") => i.saturating_sub(1),
                Some(i) => (i + 1).min(last),
            };
            palette.selected = rows.get(index).map(|row| row.id.clone());
            cx.notify();
            return;
        } else if !modified
            && let Some(text) = &keystroke.key_char
            && !text.chars().any(char::is_control)
        {
            palette.query.push_str(text);
        } else {
            return;
        }
        self.select_first_match();
        cx.notify();
    }

    /// Edit the sidebar filter. The box is a plain focusable element rather
    /// than a full text field — it only ever needs append/erase/clear.
    fn handle_filter_key(&mut self, keystroke: &gpui::Keystroke, cx: &mut Context<Self>) {
        match keystroke.key.as_str() {
            "backspace" => {
                self.filter.pop();
            }
            "escape" => self.filter.clear(),
            _ => {
                if let Some(ch) = keystroke.key_char.as_ref()
                    && ch.chars().all(|c| !c.is_control())
                {
                    self.filter.push_str(ch);
                }
            }
        }
        self.regroup();
        cx.notify();
    }

    fn set_vms(&mut self, vms: Vec<Vm>) {
        if let Overlay::ContextMenu { id, .. } = &self.overlay
            && !vms.iter().any(|v| &v.id == id)
        {
            self.overlay = Overlay::None;
        }
        self.incus.vms = vms;
        self.regroup();
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A repaint is about to happen, so whatever frame the console handed
        // over has been consumed — let its session build the next one. This is
        // what paces frame production to the renderer instead of to a timer.
        for tab in self.tabs.iter().filter(|t| self.visible(t)) {
            tab.handle.frame_painted();
        }
        self.render_seq = self.render_seq.wrapping_add(1);
        self.release_retired_frames(window);
        self.sync_fullscreen(window, cx);
        let immersive = self.fullscreen.active;

        div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme::bg())
            .on_modifiers_changed(cx.listener(
                |state, event: &gpui::ModifiersChangedEvent, window, cx| {
                    // The Cmd badges on tabs are driven by this same state, so a
                    // change in it is exactly when the tab bar needs repainting.
                    let had_cmd = state.held_modifiers.platform;
                    if matches!(state.overlay, Overlay::None)
                        && state.console_focus.is_focused(window)
                    {
                        state.sync_modifiers(event.modifiers);
                        state.sync_capslock(event.capslock);
                    } else {
                        state.held_modifiers = event.modifiers;
                        state.held_capslock = event.capslock.on;
                    }
                    if had_cmd != event.modifiers.platform {
                        cx.notify();
                    }
                },
            ))
            .when(!immersive, |el| el.child(self.render_tab_bar(cx)))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(!immersive && self.sidebar_visible, |el| {
                        el.child(self.render_sidebar(window, cx))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            // Let this pane be narrower than the image's
                            // intrinsic size instead of forcing the layout
                            // wider.
                            .min_w_0()
                            .overflow_hidden()
                            .h_full()
                            .child(self.render_console(cx)),
                    ),
            )
            .when(!immersive, |el| {
                el.child(self.render_status_bar(window, cx))
            })
            .when(immersive, |el| el.child(self.render_fullscreen(window, cx)))
            .children(self.render_clipboard_progress(cx))
            .when(self.overlay.palette().is_some(), |el| {
                el.child(self.render_palette(cx))
            })
            .children(self.render_context_menu(window, cx))
            .children(self.render_profile_menu(window, cx))
            .children(self.render_details(cx))
            .children(self.render_rename(cx))
            .children(self.render_remotes(cx))
            .children(self.render_direct(cx))
            .children(self.render_tools(cx))
            .children(self.render_remote_switcher(window, cx))
    }
}

fn main() {
    Application::new().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1180.0), px(760.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                // Draw our own title area: the tab bar doubles as the
                // titlebar, so the system chrome would only waste a strip.
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("inm".into()),
                    appears_transparent: true,
                    // Clear of the traffic lights, vertically centred in the
                    // 38px tab strip.
                    traffic_light_position: Some(gpui::point(px(13.0), px(13.0))),
                }),
                ..Default::default()
            },
            |window, cx| {
                cx.new(|cx| {
                    let name =
                        incus_remote::default_remote_name().unwrap_or_else(|_| "local".into());
                    let remotes = incus_remote::list_remotes();
                    let remotes_loaded = remotes.is_ok();
                    let mut state = Workspace::new(
                        cx,
                        name.clone(),
                        incus_remote::resolve(&name),
                        remotes.unwrap_or_default(),
                        scancode::HostLayout::detect(),
                    );
                    state.rdp = rdp::RdpProvider::load();
                    state.vnc = vnc::VncProvider::open(profiles::config_path("vnc.json"));
                    state.load_navigation();
                    state.load_bindings();
                    state.restore_workspace(remotes_loaded);
                    cx.on_app_quit(|s, _| {
                        s.save_workspace();
                        async {}
                    })
                    .detach();
                    cx.on_release(|s, _| s.save_workspace()).detach();
                    state.refresh(window, cx);
                    state.start_event_listener(window, cx);
                    state.start_refresh_watchdog(window, cx);
                    state.watch_audio(cx);
                    // Everything typed in this window is meant literally, not
                    // composed by an IME — see `input_source`.
                    cx.on_blur(&state.console_focus, window, |state, _, _| {
                        state.release_on_blur()
                    })
                    .detach();
                    cx.observe_window_activation(window, |state, window, cx| {
                        if window.is_window_active() {
                            input_source::switch_to_ascii_capable();
                        } else {
                            // Selecting a source is global, so leaving inm
                            // has to hand the user's own IME back.
                            state.release_on_blur();
                            state.held_modifiers = Default::default();
                            cx.notify();
                            input_source::restore();
                        }
                    })
                    .detach();
                    // Focus the console up front so the shortcuts work before
                    // anything has been opened.
                    window.focus(&state.console_focus);
                    state
                })
            },
        )
        .unwrap();
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests;
