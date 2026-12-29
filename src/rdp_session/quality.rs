//! Sample delivered frames and expire server-provided network measurements.
use std::time::Duration;
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Quality {
    pub fps: Option<u32>,
    pub rtt_ms: Option<u32>,
    pub bandwidth_kbps: Option<u32>,
}

impl Quality {
    pub fn label(self) -> String {
        let mut parts = vec![match self.fps {
            Some(rate) => format!("{rate} fps"),
            None => "— fps".into(),
        }];
        if let Some(ms) = self.rtt_ms {
            parts.push(format!("RTT {ms} ms"));
        }
        if let Some(kbps) = self.bandwidth_kbps {
            parts.push(if kbps < 1000 {
                format!("{kbps} kb/s")
            } else {
                format!("{:.1} Mb/s", f64::from(kbps) / 1000.)
            });
        }
        parts.join(" · ")
    }
}

// Count complete frames offered to the UI, not network packets or window
// repaints. A quiet desktop can legitimately deliver zero updates.
#[derive(Default)]
pub(super) struct Meter {
    quality: Quality,
    last: Option<Quality>,
    frames: u32,
    network_at: Option<tokio::time::Instant>,
}

impl Meter {
    pub(super) fn delivered(&mut self) {
        self.frames += 1;
    }

    pub(super) fn network(&mut self, rtt: u32, bandwidth: Option<u32>) {
        self.quality.rtt_ms = Some(rtt);
        self.quality.bandwidth_kbps = bandwidth;
        self.network_at = Some(tokio::time::Instant::now());
    }

    pub(super) fn sample(&mut self, elapsed: Duration, visible: bool) -> Option<Quality> {
        if self
            .network_at
            .is_some_and(|at| at.elapsed() >= Duration::from_secs(15))
        {
            self.network_at = None;
            self.quality.rtt_ms = None;
            self.quality.bandwidth_kbps = None;
        }
        let frames = std::mem::take(&mut self.frames);
        self.quality.fps = (visible && !elapsed.is_zero())
            .then(|| (f64::from(frames) / elapsed.as_secs_f64()).round() as u32);
        if self.last == Some(self.quality) {
            return None;
        }
        self.last = Some(self.quality);
        Some(self.quality)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quality_counts_delivered_frames_and_skips_unchanged_or_unreported_values() {
        let mut meter = Meter {
            frames: 36,
            ..Default::default()
        };
        let first = meter.sample(Duration::from_millis(1200), true).unwrap();
        assert_eq!(first.label(), "30 fps");
        let second = Duration::from_secs(1);
        assert_eq!(meter.sample(second, true).unwrap().label(), "0 fps");
        assert!(meter.sample(second, true).is_none());
        meter.quality.rtt_ms = Some(17);
        meter.quality.bandwidth_kbps = Some(12300);
        assert_eq!(
            meter.sample(second, true).unwrap().label(),
            "0 fps · RTT 17 ms · 12.3 Mb/s"
        );
        assert_eq!(meter.sample(second, false).unwrap().fps, None);
        meter.quality.bandwidth_kbps = None;
        assert_eq!(
            meter.sample(second, true).unwrap().label(),
            "0 fps · RTT 17 ms"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn stale_network_samples_do_not_describe_an_idle_or_recovered_link() {
        let mut meter = Meter::default();
        meter.network(50, Some(800));
        let elapsed = Duration::from_secs(1);
        assert_eq!(
            meter.sample(elapsed, true).unwrap().label(),
            "0 fps · RTT 50 ms · 800 kb/s"
        );
        tokio::time::advance(Duration::from_secs(15)).await;
        assert_eq!(meter.sample(elapsed, true).unwrap().label(), "0 fps");
        meter.network(20, None);
        assert_eq!(
            meter.sample(elapsed, true).unwrap().label(),
            "0 fps · RTT 20 ms"
        );
    }
}
