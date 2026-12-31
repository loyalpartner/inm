//! Shared UI / transport boundary for embedded consoles.
use crate::spice_session::ConsoleProxy;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::runtime::Runtime;

/// A monitor in framebuffer pixels, including its desktop offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Screen {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Screen {
    pub fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// Keep geometry with its image when the UI coalesces pending frames.
pub struct ConsoleFrame {
    pub image: Arc<gpui::RenderImage>,
    pub screens: Option<[Screen; 2]>,
}

impl From<Arc<gpui::RenderImage>> for ConsoleFrame {
    fn from(image: Arc<gpui::RenderImage>) -> Self {
        Self {
            image,
            screens: None,
        }
    }
}

/// SPICE_MOUSE_MODE_* (spice-protocol enums.h).
pub(crate) const MOUSE_MODE_SERVER: i32 = 1;
pub(crate) const MOUSE_MODE_CLIENT: i32 = 2;

/// How often a changed surface is turned into a frame.
///
/// A rate cap, not just coalescing of spice-gtk's per-draw damage events:
/// every new frame is a distinct `RenderImage`, so the renderer uploads a
/// full-screen texture for it, while repaints *between* frames reuse the
/// cached one for free.
///
/// 60 matches the display; `INM_FPS` lowers it for hardware that cannot keep
/// up with a full-screen texture upload per frame.
pub fn frame_interval() -> Duration {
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

/// Input events sent from the UI thread into the current session.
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
    HorizontalScroll {
        right: bool,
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
    wake: Arc<tokio::sync::Notify>,
}

impl FrameBudget {
    /// A console starts visible: it is opened because the user wants to see it.
    pub fn new() -> Self {
        Self {
            visible: Arc::new(AtomicBool::new(true)),
            in_flight: Arc::new(AtomicBool::new(false)),
            wake: Arc::default(),
        }
    }

    /// Whether the producer may build a frame right now.
    pub fn is_visible(&self) -> bool {
        self.visible.load(Ordering::Relaxed)
    }

    pub fn may_produce(&self) -> bool {
        self.is_visible() && !self.in_flight.load(Ordering::Relaxed)
    }

    /// A frame has been handed over and is not painted yet.
    pub fn took_frame(&self) {
        self.in_flight.store(true, Ordering::Relaxed);
    }

    /// The UI has painted what it was given.
    pub fn painted(&self) {
        if self.in_flight.swap(false, Ordering::Relaxed) {
            self.wake.notify_one()
        }
    }

    pub async fn ready(&self) {
        while !self.may_produce() {
            self.wake.notified().await;
        }
    }

    /// Hidden consoles stop converting: a 1280x800 surface would otherwise
    /// cost that copy up to 60 times a second for pixels nobody sees.
    ///
    /// Coming back on screen also cancels any outstanding debt — whatever the
    /// UI was still owed a paint for is stale now, and leaving `in_flight` set
    /// would stop the producer from building the fresh frame this console is
    /// about to need.
    pub fn set_visible(&self, visible: bool) {
        self.visible.store(visible, Ordering::Relaxed);
        if visible {
            self.painted();
            self.wake.notify_one();
        }
    }
}

pub struct ConsoleHandle {
    pub(crate) peer: Arc<std::sync::OnceLock<std::net::SocketAddr>>,
    pub audio: crate::audio::Monitor,
    pub(crate) input: tokio::sync::mpsc::UnboundedSender<InputEvent>,
    pub(crate) budget: FrameBudget,
    /// Live pointer mode, so the UI can tell absolute from relative.
    pub(crate) mouse_mode: Arc<AtomicI32>,
    pub(crate) _proxy: Option<ConsoleProxy>,
    pub(crate) failure: Arc<Mutex<Option<String>>>,
}

impl ConsoleHandle {
    pub fn channel() -> (Self, tokio::sync::mpsc::UnboundedReceiver<InputEvent>) {
        let (input, rx) = tokio::sync::mpsc::unbounded_channel();
        (
            Self {
                input,
                audio: Default::default(),
                peer: Arc::default(),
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

    /// Shut down the worker and release any Incus tunnel.
    pub fn stop(self) {
        let _ = self.input.send(InputEvent::Shutdown);
        // `_proxy`'s `Drop` does the rest.
    }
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
