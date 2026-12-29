//! Transport recovery is limited to a server-issued session cookie. IronRDP
//! reuses the login path for a retry and waits 30 seconds for our decision.
use super::{EventNotice, InputEvent};
use futures::channel::mpsc::UnboundedSender;
use std::time::{Duration, SystemTime};
use tokio::{
    net::TcpStream,
    sync::mpsc::UnboundedReceiver,
    time::{sleep, timeout},
};

/// A manually approved TLS exception belongs to one running client.
/// A new certificate or a different validation error requires manual review.
#[derive(Default)]
pub(super) struct Trust {
    pub automatic: bool,
    approved: Option<([u8; 32], String)>,
}

impl Trust {
    pub fn allows(
        &mut self,
        fingerprint: [u8; 32],
        reason: &str,
        confirm: impl FnOnce() -> bool,
    ) -> bool {
        if self.automatic {
            return self
                .approved
                .as_ref()
                .is_some_and(|(cert, error)| *cert == fingerprint && error == reason);
        }
        if !confirm() {
            return false;
        }
        self.approved = Some((fingerprint, reason.to_owned()));
        true
    }
}

pub(super) fn woke(previous: SystemTime, now: SystemTime) -> bool {
    // On macOS a monotonic timer may pause while the machine sleeps.
    now.duration_since(previous)
        .is_ok_and(|gap| gap >= Duration::from_secs(6))
}

// Only IronRDP can offer a server-issued resume cookie. Do not retry initial
// logins, repeat a failed attempt, or loop when a restored link keeps dropping.
pub(super) fn allow_resume(ready: bool, attempt: u32, since_last: Option<Duration>) -> bool {
    ready && attempt == 1 && since_last.is_none_or(|age| age >= Duration::from_secs(60))
}

pub(super) enum Outcome {
    Ready,
    Offline,
    Cancelled,
}

// Check only the interrupted session's own endpoint, without sending data.
// This keeps a Wi-Fi handover from consuming the single authenticated retry.
pub(super) async fn await_link(
    endpoint: &str,
    notices: &UnboundedSender<EventNotice>,
    inputs: &mut UnboundedReceiver<InputEvent>,
) -> Outcome {
    let wait = async {
        for delay in [2, 4, 8] {
            for remaining in (1..=delay).rev() {
                if notices
                    .unbounded_send(EventNotice::Reconnecting(remaining))
                    .is_err()
                {
                    return Outcome::Cancelled;
                }
                sleep(Duration::from_secs(1)).await;
            }
            if notices
                .unbounded_send(EventNotice::Reconnecting(0))
                .is_err()
            {
                return Outcome::Cancelled;
            }
            if matches!(
                timeout(Duration::from_secs(2), TcpStream::connect(endpoint)).await,
                Ok(Ok(_))
            ) {
                return Outcome::Ready;
            }
        }
        Outcome::Offline
    };
    tokio::pin!(wait);
    loop {
        tokio::select! {
            biased;
            input = inputs.recv() => {
                if matches!(input, None | Some(InputEvent::Shutdown)) {
                    return Outcome::Cancelled;
                }
                // Discard input generated just before the disconnect notice.
            }
            result = &mut wait => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{StreamExt, channel::mpsc};
    use tokio::sync::mpsc::unbounded_channel;

    #[test]
    fn resume_needs_a_working_session_and_respects_cooldown() {
        assert!(!allow_resume(false, 1, None));
        assert!(!allow_resume(true, 2, None));
        assert!(allow_resume(true, 1, None));
        assert!(!allow_resume(true, 1, Some(Duration::from_secs(59))));
        assert!(allow_resume(true, 1, Some(Duration::from_secs(60))));
    }

    #[test]
    fn automatic_recovery_never_extends_a_trust_exception() {
        let mut trust = Trust::default();
        assert!(trust.allows([1; 32], "untrusted", || true));
        trust.automatic = true;
        assert!(trust.allows([1; 32], "untrusted", || panic!()));
        assert!(!trust.allows([2; 32], "untrusted", || panic!()));
        assert!(!trust.allows([1; 32], "expired", || panic!()));
        let mut new_tab = Trust {
            automatic: true,
            ..Default::default()
        };
        assert!(!new_tab.allows([1; 32], "untrusted", || panic!()));
    }

    #[test]
    fn wake_detection_ignores_normal_ticks_and_clock_rollback() {
        let t = SystemTime::now();
        assert!(!woke(t, t + Duration::from_secs(1)));
        assert!(!woke(t, t - Duration::from_secs(30)));
        assert!(woke(t, t + Duration::from_secs(60)));
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_during_countdown_drops_old_input_and_never_dials() {
        let (events, mut ui) = mpsc::unbounded();
        let (tx, mut rx) = unbounded_channel();
        let (end, ()) = tokio::join!(await_link("127.0.0.1:0", &events, &mut rx), async {
            assert!(matches!(
                ui.next().await,
                Some(EventNotice::Reconnecting(2))
            ));
            tx.send(InputEvent::KeyPress(1)).unwrap();
            assert!(matches!(
                ui.next().await,
                Some(EventNotice::Reconnecting(1))
            ));
            tx.send(InputEvent::Shutdown).unwrap();
        });
        assert!(matches!(end, Outcome::Cancelled));
        assert!(ui.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn offline_wait_is_bounded_by_the_cookie_decision_window() {
        let (events, mut ui) = mpsc::unbounded();
        let (_tx, mut rx) = unbounded_channel();
        let start = tokio::time::Instant::now();
        // Missing port makes the dial fail locally without any network access.
        let result = await_link("127.0.0.1", &events, &mut rx).await;
        assert!(matches!(result, Outcome::Offline));
        assert!(start.elapsed() >= Duration::from_secs(14));
        assert!(start.elapsed() < Duration::from_secs(30));
        let mut attempts = 0;
        while let Ok(notice) = ui.try_recv() {
            if matches!(notice, EventNotice::Reconnecting(0)) {
                attempts += 1;
            }
        }
        assert_eq!(attempts, 3);
    }

    #[tokio::test]
    async fn reachable_peer_receives_no_login_data_from_readiness_check() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (events, _ui) = mpsc::unbounded();
        let (_tx, mut rx) = unbounded_channel();
        let outcome = await_link(&addr, &events, &mut rx).await;
        assert!(matches!(outcome, Outcome::Ready));
        let (mut socket, _) = listener.accept().await.unwrap();
        assert_eq!(socket.read(&mut [0]).await.unwrap(), 0);
    }
}
