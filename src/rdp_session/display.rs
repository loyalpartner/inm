//! Logical and high-DPI monitor sizing, including hidden panes and reconnects.
use ironrdp_client::rdp::{RdpInputEvent, RdpInputSender};
use tokio::sync::watch;
use tokio::time::{Duration, Instant, sleep_until};
pub type Desktop = (u16, u16);

pub const DUAL_DESKTOP: Desktop = (3840, 1080);

pub(super) fn dual_layout() -> ironrdp_pdu::gcc::ClientMonitorData {
    use ironrdp_pdu::gcc::{ClientMonitorData, Monitor, MonitorFlags};
    // GCC coordinates include the last pixel. Windows places (0,0) on the primary.
    let width = i32::from(DUAL_DESKTOP.0 / 2);
    let bottom = i32::from(DUAL_DESKTOP.1) - 1;
    ClientMonitorData {
        monitors: vec![
            Monitor {
                left: 0,
                top: 0,
                right: width - 1,
                bottom,
                flags: MonitorFlags::PRIMARY,
            },
            Monitor {
                left: width,
                top: 0,
                right: 2 * width - 1,
                bottom,
                flags: MonitorFlags::empty(),
            },
        ],
    }
}

pub(super) fn matches_dual(monitors: &[ironrdp_pdu::gcc::Monitor]) -> bool {
    monitors.len() == 2 && dual_layout().monitors.iter().all(|m| monitors.contains(m))
}

/// Use logical pixels for a readable desktop on Retina screens. Avoid
/// negotiating transient zero-sized layouts and cap the full-frame allocation.
pub fn desktop(size: gpui::Size<gpui::Pixels>) -> Option<Desktop> {
    let w = f32::from(size.width);
    let h = f32::from(size.height);
    if !w.is_finite() || !h.is_finite() || w < 200. || h < 200. {
        return None;
    }
    let scale = (4096. / w.max(h)).min(1.);
    Some((
        ((w * scale) as u16).max(200) & !1,
        ((h * scale) as u16).max(200),
    ))
}

/// Keep the requested DPI and pixel dimensions together during debounce,
/// including when a window crosses displays without changing logical size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Display {
    pub size: Desktop,
    pub scale: u32,
}

impl Display {
    pub fn standard(size: Desktop) -> Self {
        Self { size, scale: 100 }
    }

    pub fn fit(size: gpui::Size<gpui::Pixels>, factor: f32) -> Option<Self> {
        let logical = desktop(size)?;
        let (w, h) = (f32::from(size.width), f32::from(size.height));
        if !factor.is_finite() || factor <= 1.0 {
            return Some(Self::standard(logical));
        }
        // Bound GPU upload size even on 3x displays. Scale Windows UI by
        // the effective factor, otherwise the resulting text is too small.
        let scale = (factor.min(2.).min(4096. / w.max(h)) * 100.).floor() as u32;
        if scale <= 100 {
            return Some(Self::standard(logical));
        }
        let factor = scale as f32 / 100.;
        let size = desktop(gpui::size(gpui::px(w * factor), gpui::px(h * factor)))?;
        Some(Self { size, scale })
    }
}

const RESIZE_DELAY: Duration = Duration::from_millis(300);

pub(super) struct Resizes {
    sizes: watch::Receiver<Option<Display>>,
    requested: Display,
    initial: Desktop,
    enabled: bool,
    pending: Option<(Instant, Display)>,
}

impl Resizes {
    pub fn new(initial: Desktop, sizes: watch::Receiver<Option<Display>>) -> Self {
        Self {
            sizes,
            requested: Display::standard(initial),
            initial,
            enabled: true,
            pending: None,
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }
    pub fn disable(&mut self) {
        self.enabled = false;
        self.pending = None;
    }

    pub fn resume(&mut self) {
        if !self.enabled {
            return;
        }
        // The server can come back at the original negotiated dimensions.
        self.pending = None;
        self.requested = Display::standard(self.initial);
        self.sizes.mark_changed();
    }

    // The outer session loop can cancel this future on each network event.
    // Keep the deadline on the receiver so traffic cannot starve a resize.
    pub async fn next(&mut self) -> Option<Display> {
        loop {
            let changed = match self.pending {
                None => self.sizes.changed().await,
                Some((at, display)) => tokio::select! {
                    biased;
                    changed = self.sizes.changed() => changed,
                    _ = sleep_until(at) => {
                        self.pending = None;
                        return Some(display);
                    }
                },
            };
            changed.ok()?;
            self.pending = self
                .sizes
                .borrow_and_update()
                .filter(|size| *size != self.requested)
                .map(|size| (Instant::now() + RESIZE_DELAY, size));
        }
    }

    pub fn send(&mut self, display: Display, input: &RdpInputSender) {
        if *self.sizes.borrow() != Some(display) {
            return;
        }
        let (width, height) = display.size;
        let resize = RdpInputEvent::Resize {
            width,
            height,
            scale_factor: display.scale,
            physical_size: None,
        };
        if input.try_send(resize).is_ok() {
            self.requested = display;
        } else {
            self.pending = Some((Instant::now() + RESIZE_DELAY, display));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_uses_logical_even_width_and_ignores_transient_layouts() {
        let size = |w, h| desktop(gpui::size(gpui::px(w), gpui::px(h)));
        assert_eq!(size(951.9, 700.), Some((950, 700)));
        assert_eq!(size(0., 720.), None);
        assert_eq!(size(f32::NAN, 300.), None);
        assert_eq!(size(8192., 4096.), Some((4096, 2048)));
    }

    #[test]
    fn hidpi_uses_effective_scale_and_limits_allocations() {
        let fit = |w, h, f| Display::fit(gpui::size(gpui::px(w), gpui::px(h)), f).unwrap();
        assert_eq!(
            fit(951., 700., 2.),
            Display {
                size: (1902, 1400),
                scale: 200
            }
        );
        assert_eq!(
            fit(1200., 800., 1.5),
            Display {
                size: (1800, 1200),
                scale: 150
            }
        );
        assert_eq!(
            fit(2560., 1440., 2.),
            Display {
                size: (4096, 2304),
                scale: 160
            }
        );
        assert_eq!(fit(5120., 2880., 2.), Display::standard((4096, 2304)));
        assert_eq!(fit(901., 500., f32::NAN), Display::standard((900, 500)));
        assert_eq!(
            Display::fit(gpui::size(gpui::px(0.), gpui::px(600.)), 2.),
            None
        );
    }

    #[tokio::test(start_paused = true)]
    async fn resize_debounce_survives_other_events_but_hiding_cancels_it() {
        use tokio::time::timeout;
        let initial = (800, 600);
        let target = Display {
            size: (1600, 1200),
            scale: 200,
        };
        let (tx, rx) = watch::channel(Some(Display::standard(initial)));
        let mut sizes = Resizes::new(initial, rx);
        tx.send(Some(target)).unwrap();
        let start = Instant::now();
        for _ in 0..2 {
            assert!(
                timeout(Duration::from_millis(100), sizes.next())
                    .await
                    .is_err()
            );
        }
        assert_eq!(sizes.next().await, Some(target));
        assert!(start.elapsed() < Duration::from_millis(350));
        let (sender, mut input) = RdpInputSender::channel(2);
        sizes.send(target, &sender);
        assert!(matches!(
            input.try_recv(),
            Ok(RdpInputEvent::Resize {
                width: 1600,
                height: 1200,
                scale_factor: 200,
                ..
            })
        ));
        sizes.resume();
        assert_eq!(sizes.next().await, Some(target));
        sizes.send(target, &sender);
        tx.send(Some(Display::standard(initial))).unwrap();
        assert!(
            timeout(Duration::from_millis(100), sizes.next())
                .await
                .is_err()
        );
        tx.send(None).unwrap();
        assert!(timeout(Duration::from_secs(1), sizes.next()).await.is_err());
        drop(tx);
        assert_eq!(sizes.next().await, None);
    }
}
