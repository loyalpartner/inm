mod incus;
mod incus_remote;
mod input_source;
mod remote_command;
mod scancode;
mod spice_session;
mod ui;

use gpui::{
    App, AppContext, Application, Bounds, Context, InteractiveElement, IntoElement, ParentElement,
    PromptLevel, Render, RenderImage, SharedString, Styled, Window, WindowBounds, WindowOptions,
    div, prelude::FluentBuilder, px, size,
};
use incus::{Vm, VmId};
use incus_remote::Remote;
use scancode::{SPICE_BUTTON_WHEEL_DOWN, SPICE_BUTTON_WHEEL_UP};
use spice_session::InputEvent;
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
/// reported nothing — see [`IncusManager::start_refresh_watchdog`]. Long,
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

/// One open console tab: a live SPICE session plus its latest frame. Tabs stay
/// connected while in the background, which is the point — switching back is
/// instant instead of a fresh connect.
struct ConsoleTab {
    serial: u64,
    id: VmId,
    handle: spice_session::ConsoleHandle,
    frame: Option<Arc<RenderImage>>,
    /// Leftover fractional wheel movement below one notch, per tab so
    /// switching tabs mid-scroll doesn't carry another guest's remainder.
    scroll_remainder: f32,
}

impl ConsoleTab {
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
    /// The highlighted VM itself. An index would silently point at a different
    /// machine when the background refresh reorders the matches.
    selected: Option<VmId>,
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
    RemoteSwitcher,
    Remotes(Box<ui::RemoteManager>),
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

/// Last laid-out bounds of the console element, recorded during paint so
/// mouse events can be mapped from window space into guest space.
#[derive(Clone, Default)]
struct ConsoleBounds(Arc<std::sync::Mutex<Option<gpui::Bounds<gpui::Pixels>>>>);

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
    id: VmId,
    serial: u64,
    abort: tokio::task::AbortHandle,
}

struct IncusManager {
    remote: Result<Arc<Remote>, String>,
    refreshing: bool,
    refresh_again: bool,
    changing: HashSet<VmId>,
    next_session: u64,
    wanted: Option<u64>,
    details_seq: u64,
    vms: Vec<Vm>,
    /// Open console tabs, in tab-bar order.
    tabs: Vec<ConsoleTab>,
    tab_scroll: gpui::ScrollHandle,
    reveal_tab: bool,
    /// Which tab is shown; also the target for keyboard and mouse input.
    active: Option<VmId>,
    /// Instances currently being connected, shown as pending tabs so a click
    /// gives immediate feedback.
    connecting: Vec<Pending>,
    collapsed: Vec<SharedString>,
    filter: String,
    /// `vms` grouped by project and filtered, cached because `render` runs on
    /// every delivered video frame while this only changes on a refresh or a
    /// filter edit.
    grouped: Vec<(SharedString, Vec<Vm>)>,
    /// Status-bar messages, oldest first.
    messages: Vec<Message>,
    /// Hands each message a distinct identity, so an expiry timer clears the
    /// message it was started for and not a later one that happens to read
    /// the same.
    next_message_id: u64,
    sidebar_visible: bool,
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
    console_bounds: ConsoleBounds,
    console_focus: gpui::FocusHandle,
    filter_focus: gpui::FocusHandle,
    host_layout: scancode::HostLayout,
    /// Remotes read from the `incus` CLI's own `config.yml` (only the ones
    /// that are actual Incus servers, not plain image servers).
    remotes: Vec<incus_remote::Entry>,
    remote_focus: gpui::FocusHandle,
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

impl Drop for IncusManager {
    fn drop(&mut self) {
        if let Some(task) = self.event_task.take() {
            task.abort();
        }
        for pending in self.connecting.drain(..) {
            pending.abort.abort();
        }
    }
}

impl IncusManager {
    fn new(
        cx: &mut Context<Self>,
        name: String,
        remote: Result<Arc<Remote>, String>,
        remotes: Vec<incus_remote::Entry>,
        host_layout: scancode::HostLayout,
    ) -> Self {
        Self {
            remote,
            refreshing: false,
            refresh_again: false,
            changing: HashSet::new(),
            next_session: 0,
            wanted: None,
            details_seq: 0,
            vms: Vec::new(),
            tabs: Vec::new(),
            tab_scroll: gpui::ScrollHandle::new(),
            reveal_tab: false,
            active: None,
            connecting: Vec::new(),
            collapsed: Vec::new(),
            filter: String::new(),
            grouped: Vec::new(),
            messages: Vec::new(),
            next_message_id: 0,
            sidebar_visible: true,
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
            console_bounds: ConsoleBounds::default(),
            console_focus: cx.focus_handle(),
            filter_focus: cx.focus_handle(),
            host_layout,
            remotes,
            remote_focus: cx.focus_handle(),
            current_remote: name.into(),
            remote_epoch: 0,
            event_task: None,
        }
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refreshing {
            self.refresh_again = true;
            return;
        }
        let remote = match self.remote.clone() {
            Ok(remote) => remote,
            Err(msg) => {
                self.apply_list(self.remote_epoch, Err(msg));
                cx.notify();
                return;
            }
        };
        self.refreshing = true;
        let epoch = self.remote_epoch;
        cx.spawn_in(window, async move |this, cx| {
            let result = spice_session::runtime()
                .spawn(async move { incus::list_vms(&remote).await })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            this.update_in(cx, |state, window, cx| {
                if !state.apply_list(epoch, result) {
                    return;
                }
                if std::mem::take(&mut state.refresh_again) {
                    state.refresh(window, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn apply_list(&mut self, epoch: u64, result: Result<Vec<Vm>, String>) -> bool {
        if self.remote_epoch != epoch {
            return false;
        }
        self.refreshing = false;
        self.messages.retain(|m| m.severity != Severity::ListError);
        match result {
            Ok(vms) => self.set_vms(vms),
            Err(msg) => {
                self.push_message(msg.into(), Severity::ListError);
            }
        }
        true
    }

    /// Change the window only. The CLI default is managed separately.
    fn switch_remote(&mut self, name: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_overlay(window);
        cx.notify();
        if self.current_remote == name && self.remote.is_ok() {
            return;
        }
        let remote = match incus_remote::resolve(&name) {
            Ok(remote) => remote,
            Err(msg) => {
                self.report_error(msg);
                return;
            }
        };
        self.activate_remote(name, Ok(remote), window, cx);
    }

    fn activate_remote(
        &mut self,
        name: SharedString,
        remote: Result<Arc<Remote>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_active(None);
        if let Some(task) = self.event_task.take() {
            task.abort();
        }
        for mut tab in std::mem::take(&mut self.tabs) {
            if let Some(frame) = tab.frame.take() {
                self.retire_frame(frame);
            }
            tab.handle.stop();
        }
        for pending in self.connecting.drain(..) {
            pending.abort.abort();
        }
        self.remote = remote;
        self.refreshing = false;
        self.refresh_again = false;
        self.changing.clear();
        self.collapsed.clear();
        self.collapsed_groups.clear();
        self.filter.clear();
        self.vms.clear();
        self.grouped.clear();
        self.messages.clear();
        self.current_remote = name;
        self.remote_epoch += 1;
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
        let epoch = self.remote_epoch;
        let Ok(remote) = self.remote.clone() else {
            return;
        };
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<ListChange>();

        // The websocket read loop lives entirely on the tokio runtime — same
        // split as the SPICE frame pump in `spice_session`, since gpui's own
        // executor cannot poll a tokio I/O type directly.
        let task = spice_session::runtime().spawn(async move {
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
        if let Some(previous) = self.event_task.replace(task.abort_handle()) {
            previous.abort();
        }

        cx.spawn_in(window, async move |this, cx| {
            use futures::StreamExt;
            while let Some(change) = rx.next().await {
                let alive = this
                    .update_in(cx, |state, window, cx| {
                        // A newer listener has since taken over for a
                        // different remote; let this one die quietly.
                        if state.remote_epoch != epoch {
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
                    .update_in(cx, |state, window, cx| state.refresh(window, cx))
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

    /// Switch the visible console. Kept in one place so the "only the shown
    /// tab converts frames" invariant cannot drift between call sites.
    fn set_active(&mut self, id: Option<VmId>) {
        self.wanted = None;
        if self.active != id {
            self.release_input();
        }
        self.reveal_tab = true;
        self.active = id;
        for tab in &self.tabs {
            tab.handle
                .set_visible(self.active.as_ref() == Some(&tab.id));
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
            Overlay::ContextMenu { .. } | Overlay::RemoteSwitcher => true,
            Overlay::Remotes(_)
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

        let Ok(remote) = self.remote.clone() else {
            return;
        };
        let epoch = self.remote_epoch;
        if !self.changing.insert(id.clone()) {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let (target, name) = (id.clone(), new_name.clone());
            let result = spice_session::runtime()
                .spawn(async move { incus::rename(&remote, &target, &name).await })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            this.update_in(cx, |state, window, cx| {
                if state.remote_epoch != epoch {
                    return;
                }
                state.changing.remove(&id);
                if let Err(msg) = result {
                    state.report_error(format!("{}/{}：{msg}", id.project, id.name));
                }
                state.refresh(window, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn show_details(&mut self, id: VmId, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(remote) = self.remote.clone() else {
            return;
        };
        let epoch = self.remote_epoch;
        self.details_seq += 1;
        let seq = self.details_seq;
        self.release_input();
        self.overlay = Overlay::Details {
            id: id.clone(),
            data: Box::new(None),
        };
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let fetch_id = id.clone();
            let result = spice_session::runtime()
                .spawn(async move { incus::details(&remote, &fetch_id).await })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            this.update(cx, |state, cx| {
                if state.remote_epoch != epoch || state.details_seq != seq {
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

    fn is_open(&self, id: &VmId) -> bool {
        self.tabs.iter().any(|t| &t.id == id)
    }

    fn end_session(&mut self, serial: u64) -> bool {
        let Some(tab) = self.tabs.iter().find(|t| t.serial == serial) else {
            return false;
        };
        let reason = tab
            .handle
            .failure()
            .unwrap_or_else(|| "控制台连接已断开".into());
        let id = tab.id.clone();
        self.close_tab(&id);
        self.report_error(format!("{}：{reason}", id.name));
        true
    }

    fn close_tab(&mut self, id: &VmId) {
        if let Some(pos) = self.tabs.iter().position(|t| &t.id == id) {
            if self.active.as_ref() == Some(id) {
                self.release_input();
            }
            let mut tab = self.tabs.remove(pos);
            // Same reason the frame pump retires images: the atlas slot has to
            // be released explicitly, but only once the GPU can no longer be
            // reading it.
            if let Some(frame) = tab.frame.take() {
                self.retire_frame(frame);
            }
            tab.handle.stop();
            if self.active.as_ref() == Some(id) {
                // Fall back to the neighbour that took its place.
                let next = self
                    .tabs
                    .get(pos)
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
    fn focus_tab(&mut self, id: &VmId, window: &mut Window, cx: &mut Context<Self>) {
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

        if self.is_open(&id) {
            self.set_active(Some(id));
            cx.notify();
            return;
        }
        if let Some(pending) = self.connecting.iter().find(|p| p.id == id) {
            self.wanted = Some(pending.serial);
            return;
        }
        self.next_session += 1;
        self.wanted = Some(self.next_session);
        self.connect_console(id, self.next_session, false, window, cx);
    }

    fn cancel_pending(&mut self, serial: u64) {
        if let Some(pos) = self.connecting.iter().position(|p| p.serial == serial) {
            self.connecting.remove(pos).abort.abort();
        }
        if self.wanted == Some(serial) {
            self.wanted = None;
        }
    }

    fn attach_console(&mut self, serial: u64, id: VmId, handle: spice_session::ConsoleHandle) {
        let tab = ConsoleTab {
            serial,
            id: id.clone(),
            handle,
            frame: None,
            scroll_remainder: 0.0,
        };
        // Keep a project's tabs adjacent so groups stay
        // contiguous, the way Chrome moves a tab into its
        // group rather than leaving it stranded.
        match self.tabs.iter().rposition(|t| t.id.project == id.project) {
            Some(last) => self.tabs.insert(last + 1, tab),
            None => self.tabs.push(tab),
        }
        // The user may now be typing into a dialog or have selected a different tab.
        if self.wanted == Some(serial) || self.active.is_none() {
            let wanted = self.wanted;
            self.set_active(Some(id));
            if wanted != Some(serial) {
                self.wanted = wanted;
            }
        } else if let Some(tab) = self.tabs.iter().find(|t| t.serial == serial) {
            tab.handle.set_visible(false);
        }
    }

    fn connect_console(
        &mut self,
        id: VmId,
        serial: u64,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(remote) = self.remote.clone() else {
            return;
        };
        let task =
            spice_session::runtime().spawn(spice_session::start_console(remote, id.clone(), force));
        self.connecting.retain(|p| p.serial != serial);
        self.reveal_tab = true;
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
                Ok((handle, mut frames)) => {
                    if this
                        .update(cx, |state, cx| {
                            state.connecting.retain(|p| p.serial != serial);
                            state.attach_console(serial, id.clone(), handle);
                            cx.notify();
                        })
                        .is_err()
                    {
                        return;
                    }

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
                                let Some(tab) = state.tabs.iter_mut().find(|t| t.serial == serial)
                                else {
                                    return false;
                                };
                                let previous = tab.frame.replace(image);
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
                }
                Err(spice_session::StartError::AlreadyConnected) => {
                    let answer = cx.prompt(
                        PromptLevel::Warning,
                        &spice_session::StartError::AlreadyConnected.message(),
                        Some(&format!(
                            "{}/{} 已有会话，是否强制接管？",
                            id.project, id.name
                        )),
                        &["取消", "强制接管"],
                    );
                    let take_over = matches!(answer.await, Ok(1));
                    this.update_in(cx, |state, window, cx| {
                        if !state.connecting.iter().any(|p| p.serial == serial) {
                            return;
                        }
                        if take_over && !force {
                            state.connect_console(id.clone(), serial, true, window, cx);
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
        let Ok(remote) = self.remote.clone() else {
            return;
        };
        let epoch = self.remote_epoch;
        if !self.changing.insert(id.clone()) {
            return;
        }
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let target = id.clone();
            let result = spice_session::runtime()
                .spawn(async move { action.run(&remote, &target).await })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            this.update_in(cx, |state, window, cx| {
                if state.remote_epoch != epoch {
                    return;
                }
                state.changing.remove(&id);
                if let Err(msg) = result {
                    state.report_error(format!("{}/{}：{msg}", id.project, id.name));
                }
                state.refresh(window, cx);
                cx.notify();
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
        let Some(size) = tab.frame_size() else {
            return false;
        };
        let Some(bounds) = *self.console_bounds.0.lock().unwrap() else {
            return false;
        };
        let Some((x, y)) = guest_position(bounds, size, position) else {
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

    fn release_input(&mut self) {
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
        let lines = match event.delta {
            gpui::ScrollDelta::Pixels(delta) => f32::from(delta.y) / SCROLL_NOTCH,
            gpui::ScrollDelta::Lines(delta) => delta.y / SCROLL_LINES_PER_NOTCH,
        };

        let Some(tab) = self.active_tab_mut() else {
            return;
        };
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
        let Some(combo) = ["control", "alt", "delete"]
            .into_iter()
            .map(scancode::scancode_for)
            .collect::<Option<Vec<_>>>()
        else {
            return;
        };
        for code in combo.iter().copied() {
            tab.handle.send_input(InputEvent::KeyPress(code));
        }
        for code in combo.iter().rev() {
            tab.handle.send_input(InputEvent::KeyRelease(*code));
        }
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
        if self.active.is_none() {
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
        let Some(tab) = self.active_tab() else { return };
        let Some(code) = scancode::scancode_for("capslock") else {
            return;
        };
        tab.handle.send_input(InputEvent::KeyPress(code));
        tab.handle.send_input(InputEvent::KeyRelease(code));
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
        match keystroke.key.as_str() {
            "w" => {
                if let Some(id) = self.active.clone() {
                    self.close_tab(&id);
                    cx.notify();
                }
            }
            "r" => self.refresh(window, cx),
            "b" => {
                self.sidebar_visible = !self.sidebar_visible;
                cx.notify();
            }
            "f" => {
                self.sidebar_visible = true;
                window.focus(&self.filter_focus);
                cx.notify();
            }
            "p" => self.open_palette(window, cx),
            digit @ ("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9") => {
                let index = digit.parse::<usize>().unwrap_or(1) - 1;
                if let Some(id) = self.tabs.get(index).map(|t| t.id.clone()) {
                    self.set_active(Some(id));
                    window.focus(&self.console_focus);
                    cx.notify();
                }
            }
            _ => return false,
        }
        true
    }

    fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.release_input();
        self.overlay = Overlay::Palette(Palette {
            query: String::new(),
            selected: None,
        });
        window.focus(&self.palette_focus);
        cx.notify();
    }

    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = Overlay::None;
        window.focus(&self.console_focus);
        cx.notify();
    }

    /// Rows shown in the palette: every VM whose project or name contains the
    /// query, running ones first so the common case is one keystroke away.
    fn palette_matches(&self) -> Vec<Vm> {
        let Some(palette) = self.overlay.palette() else {
            return Vec::new();
        };
        let needle = palette.query.to_lowercase();
        let mut matches: Vec<Vm> = self
            .vms
            .iter()
            .filter(|vm| {
                needle.is_empty()
                    || vm.id.name.to_lowercase().contains(&needle)
                    || vm.id.project.to_lowercase().contains(&needle)
            })
            .cloned()
            .collect();
        matches.sort_by_key(|vm| !vm.running());
        matches.truncate(12);
        matches
    }

    fn handle_palette_key(
        &mut self,
        keystroke: &gpui::Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let matches = self.palette_matches();
        let Some(palette) = self.overlay.palette_mut() else {
            return;
        };

        // Resolve the highlight against the list as it stands right now, so a
        // background refresh that reorders or removes rows cannot leave the
        // selection pointing at a machine the user never highlighted.
        let current = palette
            .selected
            .as_ref()
            .and_then(|id| matches.iter().position(|vm| &vm.id == id))
            .unwrap_or(0);
        let last = matches.len().saturating_sub(1);
        let select = |index: usize, palette: &mut Palette| {
            palette.selected = matches.get(index).map(|vm| vm.id.clone());
        };

        // Readline-style navigation alongside the arrows: ⌃P/⌃N, and ⌘P
        // cycles down so holding Cmd and tapping P walks the list.
        if keystroke.modifiers.control || keystroke.modifiers.platform {
            match keystroke.key.as_str() {
                "p" if keystroke.modifiers.control => select(current.saturating_sub(1), palette),
                "n" if keystroke.modifiers.control => select((current + 1).min(last), palette),
                // ⌘P again: wrap around rather than stopping at the bottom.
                "p" => select(if current >= last { 0 } else { current + 1 }, palette),
                "u" if keystroke.modifiers.control => {
                    palette.query.clear();
                    palette.selected = None;
                }
                _ => return,
            }
            cx.notify();
            return;
        }

        match keystroke.key.as_str() {
            "escape" => {
                self.close_palette(window, cx);
                return;
            }
            "backspace" => {
                palette.query.pop();
                palette.selected = None;
            }
            "down" => select((current + 1).min(last), palette),
            "up" => select(current.saturating_sub(1), palette),
            "enter" => {
                let chosen = palette
                    .selected
                    .as_ref()
                    .and_then(|id| matches.iter().find(|vm| &vm.id == id).cloned())
                    .or_else(|| matches.first().cloned());
                if let Some(vm) = chosen {
                    self.close_palette(window, cx);
                    if vm.running() {
                        self.open_or_focus(vm.id, window, cx);
                    } else {
                        self.report_error("该虚拟机未运行");
                    }
                }
                return;
            }
            _ => {
                if let Some(ch) = keystroke.key_char.as_ref()
                    && ch.chars().all(|c| !c.is_control())
                {
                    palette.query.push_str(ch);
                    palette.selected = None;
                }
            }
        }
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
        self.vms = vms;
        self.regroup();
    }

    /// Rebuild the sidebar's grouped/filtered view. Called only when `vms` or
    /// `filter` changes — never from `render`.
    fn regroup(&mut self) {
        let needle = self.filter.to_lowercase();
        let mut groups: Vec<(SharedString, Vec<Vm>)> = Vec::new();
        for vm in &self.vms {
            if !needle.is_empty() && !vm.id.name.to_lowercase().contains(&needle) {
                continue;
            }
            match groups.last_mut() {
                Some((project, list)) if *project == vm.id.project => list.push(vm.clone()),
                _ => groups.push((vm.id.project.clone(), vec![vm.clone()])),
            }
        }
        self.grouped = groups;
    }
}

impl Render for IncusManager {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A repaint is about to happen, so whatever frame the console handed
        // over has been consumed — let its session build the next one. This is
        // what paces frame production to the renderer instead of to a timer.
        if let Some(tab) = self.active_tab() {
            tab.handle.frame_painted();
        }
        self.render_seq = self.render_seq.wrapping_add(1);
        self.release_retired_frames(window);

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
            .child(self.render_tab_bar(cx))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(self.sidebar_visible, |el| {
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
            .child(self.render_status_bar(cx))
            .when(self.overlay.palette().is_some(), |el| {
                el.child(self.render_palette(cx))
            })
            .children(self.render_context_menu(window, cx))
            .children(self.render_details(cx))
            .children(self.render_rename(cx))
            .children(self.render_remotes(cx))
            .when(matches!(self.overlay, Overlay::RemoteSwitcher), |el| {
                el.child(self.render_remote_switcher(cx))
            })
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
                    let mut state = IncusManager::new(
                        cx,
                        name.clone(),
                        incus_remote::resolve(&name),
                        incus_remote::list_remotes().unwrap_or_default(),
                        scancode::HostLayout::detect(),
                    );
                    state.refresh(window, cx);
                    state.start_event_listener(window, cx);
                    state.start_refresh_watchdog(window, cx);
                    // Everything typed in this window is meant literally, not
                    // composed by an IME — see `input_source`.
                    cx.on_blur(&state.console_focus, window, |state, _, _| {
                        state.release_input()
                    })
                    .detach();
                    cx.observe_window_activation(window, |state, window, _cx| {
                        if window.is_window_active() {
                            input_source::switch_to_ascii_capable();
                        } else {
                            // Selecting a source is global, so leaving inm
                            // has to hand the user's own IME back.
                            state.release_input();
                            state.held_modifiers = Default::default();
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
