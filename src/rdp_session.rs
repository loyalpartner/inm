//! One IronRDP client per tab. No subprocess, Incus tunnel or credential file.
mod audio;
mod display;
mod input;
mod quality;
mod recovery;
mod surface;

pub use display::{DUAL_DESKTOP, Desktop, Display, desktop};
pub use quality::Quality;

use display::Resizes;
use input::Pointer;
use ironrdp_pdu::input::fast_path::{FastPathInputEvent as Event, SynchronizeFlags};
use quality::Meter;

use crate::{
    profiles::Target,
    rdp::Profile,
    session::{self, ConsoleHandle, InputEvent},
};
use futures::channel::mpsc;
use gpui::RenderImage;
use ironrdp_client::{
    config::{ConfigBuilder, Destination},
    output_channel::{OutputEventReceiver, output_channel},
    rdp::{AutoReconnectDecision, RdpClient, RdpInputEvent, RdpInputSender, RdpOutputEvent},
};
use ironrdp_connector::ConnectorErrorKind;
use ironrdp_pdu::rdp::session_info::{
    LogonErrorNotificationData, LogonErrorNotificationDataErrorCode,
};
use sha2::{Digest, Sha256};
use smallvec::smallvec;
use std::{
    sync::{Arc, mpsc as sync},
    time::Duration,
};
use tokio::time::{Instant, sleep_until};
use zeroize::Zeroizing;

pub struct Challenge {
    pub description: String,
    pub reply: sync::Sender<bool>,
}

pub struct Control {
    /// Removed when the server falls back to a fixed desktop.
    pub resize: Option<tokio::sync::watch::Sender<Option<Display>>>,
    pub clipboard: crate::rdp_clipboard::Clipboard,
}
// Use one ordered stream so the last pre-disconnect frame can never race
// past the reconnect notice and re-enable input on a stale desktop.
pub enum EventNotice {
    Frame(Arc<RenderImage>),
    Quality(Quality),
    Reconnecting(u8),
    Wake,
    Certificate(Challenge),
    ResizeFallback,
    DualMonitor(bool),
}

pub struct Connection {
    pub control: Control,
    pub handle: ConsoleHandle,
    pub notices: mpsc::UnboundedReceiver<EventNotice>,
}

fn validate(
    endpoint: &str,
    der: &[u8],
    reason: &str,
    requests: &mpsc::UnboundedSender<EventNotice>,
) -> bool {
    let fingerprint = Sha256::digest(der)
        .chunks(16)
        .map(|chunk| {
            chunk
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join(":")
        })
        .collect::<Vec<_>>()
        .join(":\n");
    let (reply, decision) = sync::channel();
    let description = format!(
        "{endpoint}\n{reason}\n\nSHA-256\n{fingerprint}\n\n请向管理员核对证书指纹。确认一致后，才可向这台电脑发送凭据。"
    );
    if requests
        .unbounded_send(EventNotice::Certificate(Challenge { description, reply }))
        .is_err()
    {
        return false;
    }
    // rustls verification is synchronous. Keep other tabs' I/O moving while
    // the UI answers this single handshake. Dropping the prompt rejects it.
    tokio::task::block_in_place(|| {
        decision
            .recv_timeout(Duration::from_secs(60))
            .unwrap_or(false)
    })
}

fn client_options(
    initial: Desktop,
    profile: &Profile,
    monitor: &crate::audio::Monitor,
) -> ConfigBuilder {
    use ironrdp_pdu::rdp::capability_sets::MajorPlatformType;
    let mut builder = audio::configure(monitor, profile.audio);
    if profile.dual_monitor {
        builder = builder.with_monitor_layout(display::dual_layout());
    }
    builder
        .with_client_name("inm")
        .with_connection_type(ironrdp_pdu::gcc::ConnectionType::Autodetect)
        .with_client_build(1)
        .with_input_send_interval(Duration::from_millis(4))
        .with_client_dir("/")
        .with_platform(if cfg!(target_os = "macos") {
            MajorPlatformType::OSX
        } else {
            MajorPlatformType::UNIX
        })
        .with_desktop_width(initial.0)
        .with_desktop_height(initial.1)
        .with_clipboard(ironrdp_client::config::ClipboardType::Enable)
        // Disable graphical-login fallback. CredSSP still runs over TLS.
        .with_credssp(true)
        .with_tls(false)
        .with_tcp_connect_attempt_timeout(Duration::from_secs(10))
        .with_connection_timeout(Duration::from_secs(90))
        // GPUI already shows the local system cursor. Compositing the remote
        // pointer into the video adds a second copy delayed by frame delivery.
        .with_server_pointer(true)
        .with_pointer_software_rendering(false)
        .with_certificate_validation(ironrdp_tls::CertificateValidation::Strict)
}

pub struct Route {
    target: Target,
    peer: Option<std::net::SocketAddr>,
}

pub async fn route(address: &str) -> Result<Route, String> {
    let mut targets = Target::list(address, 3389)?;
    if targets.len() == 1 {
        return Ok(Route {
            target: targets.remove(0),
            peer: None,
        });
    }
    // IronRDP opens its own socket. Pin the TCP route to the winning IP,
    // retaining the configured hostname for TLS and CredSSP.
    let (target, socket) = session::runtime()
        .spawn(Target::dial(targets))
        .await
        .map_err(|_| "地址选择已中断")?
        .map_err(|e| e.to_string())?;
    let peer = socket.peer_addr().map_err(|e| e.to_string())?;
    Ok(Route {
        target,
        peer: Some(peer),
    })
}

pub fn connect(
    profile: &Profile,
    route: Route,
    mut password: Zeroizing<String>,
    initial: Desktop,
) -> Result<Connection, String> {
    let Route { target, peer } = route;
    let initial = if profile.dual_monitor {
        DUAL_DESKTOP
    } else {
        initial
    };
    let endpoint_address = peer.map_or_else(|| target.endpoint(), |p| p.to_string());
    let (requests, notices) = mpsc::unbounded();
    let events = requests.clone();
    let (resize, sizes) = tokio::sync::watch::channel(Some(Display::standard(initial)));
    let destination = Destination::from_parts(target.host, target.port);
    let expected = destination.to_string();
    let (handle, inputs) = ConsoleHandle::channel();
    let failure = handle.failure.clone();
    let denied = failure.clone();
    // Trust exceptions last only for this open session. The TLS verifier
    // calls us only if ordinary chain / hostname verification failed.
    let trust = Arc::new(std::sync::Mutex::new(recovery::Trust::default()));
    let verifier = trust.clone();
    let mut builder = client_options(initial, profile, &handle.audio)
        .with_destination(destination)
        .with_password(std::mem::take(&mut *password))
        .with_certificate_validation_callback(Arc::new(move |der, endpoint, reason| {
            let fingerprint: [u8; 32] = Sha256::digest(der).into();
            let mut trust = verifier.lock().unwrap();
            let ok = endpoint == expected
                && trust.allows(fingerprint, reason, || {
                    validate(endpoint, der, reason, &requests)
                });
            if !ok {
                let message = if trust.automatic {
                    "重连证书未通过验证，请手动连接并核对证书"
                } else {
                    "未信任远程桌面证书"
                };
                *denied.lock().unwrap() = Some(message.into());
            }
            ok
        }));
    if let Some(ip) = peer {
        let _ = handle.peer.set(ip);
        builder = builder
            .with_initial_tcp_destination(Destination::from_parts(ip.ip().to_string(), ip.port()));
    }
    builder = match profile.username.split_once('\\') {
        Some((domain, user)) => builder.with_domain(domain).with_username(user),
        None => builder.with_username(&profile.username),
    };
    let config = builder.build().map_err(|_| "RDP 连接参数无效")?;
    // A damage event can itself be a full 4K frame. Bound the queue and
    // preserve ordering across size changes and transport interruptions.
    let (sender, output) = output_channel(2);
    let client = RdpClient::new(config, sender)
        .with_auto_reconnect(1)
        .with_desktop_updates();
    let input = client.input_sender();
    let clipboard = crate::rdp_clipboard::Clipboard::new(input.clone());
    let client = client.with_cliprdr_backend_factory(Box::new(clipboard.clone()));
    let mut resizes = Resizes::new(initial, sizes);
    if profile.dual_monitor {
        // A single-monitor resize would silently replace the GCC layout.
        resizes.disable();
    }
    let session = Session {
        endpoint: endpoint_address,
        trust,
        events,
        inputs,
        input,
        budget: handle.budget.clone(),
        resizes,
        last_resume: None,
        link: Link::new(Phase::Connecting),
    };
    // IronRDP's connection future is !Send. Construct and drive it on
    // one thread, sharing the runtime's reactor with other sessions.
    let worker = move || {
        if let Err(reason) = session::runtime().block_on(session.run(client, output)) {
            failure.lock().unwrap().get_or_insert_with(|| reason.into());
        }
    };
    std::thread::Builder::new()
        .name("inm-rdp".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(worker)
        .map_err(|_| "无法创建 RDP 线程")?;
    Ok(Connection {
        handle,
        notices,
        control: Control {
            resize: (!profile.dual_monitor).then_some(resize),
            clipboard,
        },
    })
}

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(95);
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(30);
const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
const INPUT_BATCH: usize = 10;

#[derive(PartialEq, Eq)]
enum Phase {
    Connecting,
    Resuming,
    Streaming,
}

// Everything scoped to one transport. Both cookie recovery and the server's
// resize fallback must discard the previous pixels, input and measurements.
struct Link {
    phase: Phase,
    deadline: Instant,
    sampled: Instant,
    last_tick: std::time::SystemTime,
    indicators: Option<SynchronizeFlags>,
    pointer: Pointer,
    meter: Meter,
    surface: surface::Surface,
}

impl Link {
    fn new(phase: Phase) -> Self {
        let now = Instant::now();
        Self {
            phase,
            deadline: now + HANDSHAKE_TIMEOUT,
            sampled: now,
            last_tick: std::time::SystemTime::now(),
            indicators: None,
            pointer: Default::default(),
            meter: Default::default(),
            surface: Default::default(),
        }
    }
}

// Tab-scoped channels and policy survive a transport replacement.
struct Session {
    endpoint: String,
    trust: Arc<std::sync::Mutex<recovery::Trust>>,
    events: mpsc::UnboundedSender<EventNotice>,
    inputs: tokio::sync::mpsc::UnboundedReceiver<InputEvent>,
    input: RdpInputSender,
    budget: session::FrameBudget,
    resizes: Resizes,
    last_resume: Option<Instant>,
    link: Link,
}

impl Session {
    fn notify(&self, event: EventNotice) -> Result<(), &'static str> {
        self.events
            .unbounded_send(event)
            .map_err(|_| "远程桌面标签已关闭")
    }

    fn sample(&mut self) -> Result<(), &'static str> {
        let now = Instant::now();
        let wall = std::time::SystemTime::now();
        if recovery::woke(self.link.last_tick, wall) {
            if let Some(locks) = self.link.indicators {
                let _ = self
                    .input
                    .try_send(RdpInputEvent::FastPath(smallvec![Event::SyncEvent(locks)]));
            }
            self.notify(EventNotice::Wake)?;
            self.link.meter = Meter::default();
        }
        self.link.last_tick = wall;
        let elapsed = now - self.link.sampled;
        self.link.sampled = now;
        if let Some(quality) = self.link.meter.sample(elapsed, self.budget.is_visible()) {
            self.notify(EventNotice::Quality(quality))?;
        }
        Ok(())
    }

    async fn resume(&mut self, attempt: u32) -> Result<(), &'static str> {
        let ready = self.link.phase == Phase::Streaming;
        if !recovery::allow_resume(ready, attempt, self.last_resume.map(|at| at.elapsed())) {
            return Err("远程桌面连接中断，请手动重新连接");
        }
        match recovery::await_link(&self.endpoint, &self.events, &mut self.inputs).await {
            recovery::Outcome::Cancelled => return Err("已取消自动重连"),
            recovery::Outcome::Offline => return Err("远程桌面暂时不可达，请检查网络后重新连接"),
            recovery::Outcome::Ready => {}
        }
        self.trust.lock().unwrap().automatic = true;
        self.last_resume = Some(Instant::now());
        self.link = Link::new(Phase::Resuming);
        self.resizes.resume();
        Ok(())
    }

    async fn handle_output(&mut self, event: RdpOutputEvent) -> Result<(), &'static str> {
        match event {
            RdpOutputEvent::MonitorLayout(monitors) => {
                self.notify(EventNotice::DualMonitor(display::matches_dual(&monitors)))?;
            }
            RdpOutputEvent::MonitorLayoutRejected => {
                self.notify(EventNotice::DualMonitor(false))?
            }
            RdpOutputEvent::KeyboardIndicators(flags) => {
                self.link.indicators =
                    Some(SynchronizeFlags::from_bits_truncate(flags.bits() as u8));
            }
            RdpOutputEvent::NetworkCharacteristics {
                average_rtt_ms,
                bandwidth_kbps,
                ..
            } => {
                self.link.meter.network(average_rtt_ms, bandwidth_kbps);
            }
            RdpOutputEvent::AutoReconnecting {
                attempt, response, ..
            } => {
                if let Err(reason) = self.resume(attempt).await {
                    let _ = response.send(AutoReconnectDecision::Stop);
                    return Err(reason);
                }
                response
                    .send(AutoReconnectDecision::Continue)
                    .map_err(|_| "自动重连已结束，请手动重新连接")?;
            }
            RdpOutputEvent::DisplayResizeFallback(_) => {
                // A fixed desktop must never start a resize/reconnect loop.
                self.resizes.disable();
                self.link = Link::new(Phase::Connecting);
                self.notify(EventNotice::ResizeFallback)?;
            }
            RdpOutputEvent::Connected | RdpOutputEvent::AutoReconnected => {
                self.link.deadline = Instant::now() + FIRST_FRAME_TIMEOUT;
            }
            RdpOutputEvent::DesktopUpdate(update) => {
                self.link.surface.update(update)?;
                if self.link.phase != Phase::Streaming {
                    self.link.sampled = Instant::now();
                    self.link.last_tick = std::time::SystemTime::now();
                    self.trust.lock().unwrap().automatic = false;
                    self.link.phase = Phase::Streaming;
                }
            }
            RdpOutputEvent::ConnectionFailure(e) => {
                return Err(match e.kind() {
                    ConnectorErrorKind::Credssp(_) | ConnectorErrorKind::AccessDenied => {
                        "NLA 认证失败，请检查账户、密码和登录权限"
                    }
                    ConnectorErrorKind::Negotiation(_) => "RDP 协商失败，请确认服务器支持 NLA",
                    _ if self.link.phase == Phase::Resuming => {
                        "自动重连失败，请检查网络后手动重新连接"
                    }
                    _ => "RDP 连接失败，请检查地址、端口、证书和网络",
                });
            }
            RdpOutputEvent::LogonError(e) => {
                if let LogonErrorNotificationData::ErrorCode(code) = e.error_data
                    && code != LogonErrorNotificationDataErrorCode::Warning
                {
                    return Err("Windows 拒绝登录，请检查账户和密码");
                }
            }
            RdpOutputEvent::Terminated(_) => return Err("远程桌面连接已断开"),
            _ => {}
        }
        Ok(())
    }

    fn paint(&mut self) -> Result<(), &'static str> {
        if self.budget.may_produce() {
            let frame = self.link.surface.snapshot().ok_or("RDP 画面尺寸无效")?;
            self.budget.took_frame();
            self.notify(EventNotice::Frame(Arc::new(frame)))?;
            self.link.meter.delivered();
        }
        Ok(())
    }

    async fn run(
        mut self,
        client: RdpClient,
        mut output: OutputEventReceiver,
    ) -> Result<(), &'static str> {
        let run = client.run();
        tokio::pin!(run);
        let mut finished = false;
        let mut batch = Vec::with_capacity(INPUT_BATCH);
        let mut paint = tokio::time::interval(session::frame_interval());
        paint.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let ready = self.link.phase == Phase::Streaming;
            tokio::select! {
                // Drain the ordered output stream even after run() returns.
                _ = &mut run, if !finished => finished = true,
                _ = sleep_until(self.link.deadline), if !ready => return Err("RDP 握手或等待首帧超时"),
                _ = sleep_until(self.link.sampled + SAMPLE_INTERVAL), if ready => self.sample()?,
                display = self.resizes.next(), if ready && self.resizes.enabled() => {
                    let Some(display) = display else { return Ok(()) };
                    self.resizes.send(display, &self.input);
                }
                event = output.recv() => self.handle_output(event.ok_or("远程桌面连接已断开")?).await?,
                _ = async { self.budget.ready().await; paint.tick().await }, if self.link.surface.dirty => self.paint()?,
                count = self.inputs.recv_many(&mut batch, INPUT_BATCH) => {
                    if count == 0 || batch.iter().any(|event| matches!(event, InputEvent::Shutdown)) {
                        self.input.request_close();
                        return Ok(());
                    }
                    if !ready {
                        batch.clear();
                        continue;
                    }
                    let events = self.link.pointer.batch(batch.drain(..));
                    if !events.is_empty() {
                        // Never silently lose a key-up or button release.
                        self.input.try_send(RdpInputEvent::FastPath(events)).map_err(|_| "RDP 输入队列不可用，已断开")?;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::time::timeout;

    #[tokio::test]
    async fn resume_resets_link_state_without_losing_the_tab_or_reenabling_fixed_size() {
        use ironrdp_client::rdp::{DesktopUpdate, DisplayResizeFallbackReason};
        use ironrdp_pdu::geometry::InclusiveRectangle;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (events, mut ui) = mpsc::unbounded();
        let (_tx, inputs) = tokio::sync::mpsc::unbounded_channel();
        let (input, _rx) = RdpInputSender::channel(4);
        let (_sizes, rx) = tokio::sync::watch::channel(None);
        let mut session = Session {
            endpoint: listener.local_addr().unwrap().to_string(),
            trust: Default::default(),
            events,
            inputs,
            input,
            budget: session::FrameBudget::new(),
            resizes: Resizes::new((1280, 800), rx),
            last_resume: None,
            link: Link::new(Phase::Connecting),
        };
        let frame = || {
            RdpOutputEvent::DesktopUpdate(
                DesktopUpdate::new(
                    vec![0],
                    1.try_into().unwrap(),
                    1.try_into().unwrap(),
                    InclusiveRectangle {
                        left: 0,
                        top: 0,
                        right: 0,
                        bottom: 0,
                    },
                )
                .unwrap(),
            )
        };
        session.handle_output(frame()).await.unwrap();
        assert!(session.link.surface.dirty);
        session
            .handle_output(RdpOutputEvent::DisplayResizeFallback(
                DisplayResizeFallbackReason::DisplayControlUnavailable,
            ))
            .await
            .unwrap();
        assert!(matches!(ui.try_recv(), Ok(EventNotice::ResizeFallback)));
        assert!(!session.link.surface.dirty);
        session.handle_output(frame()).await.unwrap();
        session.link.indicators = Some(SynchronizeFlags::CAPS_LOCK);
        let (response, decision) = tokio::sync::oneshot::channel();
        session
            .handle_output(RdpOutputEvent::AutoReconnecting {
                disconnect_reason: 0,
                attempt: 1,
                maximum_attempts: 1,
                response,
            })
            .await
            .unwrap();
        assert_eq!(decision.await.unwrap(), AutoReconnectDecision::Continue);
        for remaining in [2, 1, 0] {
            assert!(matches!(ui.try_recv(),Ok(EventNotice::Reconnecting(n)) if n == remaining));
        }
        assert!(session.trust.lock().unwrap().automatic);
        assert!(session.link.indicators.is_none());
        assert!(!session.link.surface.dirty);
        assert!(!session.resizes.enabled());
        session
            .handle_output(RdpOutputEvent::AutoReconnected)
            .await
            .unwrap();
        assert!(session.link.phase == Phase::Resuming);
        session.handle_output(frame()).await.unwrap();
        assert!(session.link.phase == Phase::Streaming);
        assert!(!session.trust.lock().unwrap().automatic);
        session.paint().unwrap();
        assert!(matches!(ui.try_recv(), Ok(EventNotice::Frame(_))));
        assert!(session.resume(1).await.is_err());
    }

    #[test]
    fn rdp_keeps_the_pointer_out_of_desktop_frames() {
        let profile = Profile::new(None, "localhost", "fixture", "", "").unwrap();
        let config = client_options((1280, 800), &profile, &Default::default())
            .with_destination(Destination::from_parts("localhost", 3389))
            .with_username("fixture")
            .with_password("fixture")
            .build()
            .unwrap();
        assert_eq!(
            config.connector().connection_type,
            ironrdp_pdu::gcc::ConnectionType::Autodetect
        );
        assert_eq!(
            config.connector().audio_playback_mode(),
            ironrdp_connector::AudioPlaybackMode::Disabled
        );
        assert!(!config.connector().enable_audio_capture);
        assert!(!config.channels().rdpdr.enabled);
        assert!(config.connector().monitor_layout.is_none());
        assert!(config.connector().enable_server_pointer);
        assert!(!config.connector().pointer_software_rendering);
    }

    #[test]
    fn dual_desktop_and_output_audio_are_opt_in() {
        let mut profile = Profile::new(None, "localhost", "fixture", "", "").unwrap();
        profile.audio = true;
        profile.dual_monitor = true;
        let config = client_options(DUAL_DESKTOP, &profile, &Default::default())
            .with_destination(Destination::from_parts("localhost", 3389))
            .with_username("fixture")
            .with_password("fixture")
            .build()
            .unwrap();
        let channels = config.channels();
        assert!(channels.rdpdr.enabled);
        assert!(!channels.rdpdr_dvc);
        assert!(channels.rdpdr.drives.is_empty());
        assert!(!channels.rdpdr.ports && !channels.rdpdr.printers);
        let config = config.connector();
        assert_eq!(
            config.audio_playback_mode(),
            ironrdp_connector::AudioPlaybackMode::Client
        );
        assert!(!config.enable_audio_capture);
        let mut monitors = config.monitor_layout.clone().unwrap().monitors;
        assert_eq!(monitors[0].right, 1919);
        assert_eq!(monitors[1].left, 1920);
        assert_eq!(monitors[1].right, 3839);
        assert!(!display::matches_dual(&monitors[..1]));
        monitors.reverse();
        assert!(display::matches_dual(&monitors));
        monitors[0].top = 1;
        assert!(!display::matches_dual(&monitors));
    }

    async fn read_tpkt(stream: &mut (impl tokio::io::AsyncRead + Unpin)) -> Vec<u8> {
        let mut header = [0; 4];
        stream.read_exact(&mut header).await.unwrap();
        assert_eq!(header[0], 3);
        let len = usize::from(u16::from_be_bytes([header[2], header[3]]));
        let mut payload = vec![0; len - header.len()];
        stream.read_exact(&mut payload).await.unwrap();
        payload
    }

    async fn local_client() -> (Connection, tokio::net::TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let profile = Profile::new(
            None,
            &listener.local_addr().unwrap().to_string(),
            "TEST\\fixture",
            "",
            "",
        )
        .unwrap();
        let conn = connect(
            &profile,
            route(&profile.address).await.unwrap(),
            Zeroizing::new("fixture".to_owned()),
            (1280, 800),
        )
        .unwrap();
        let (mut peer, _) = listener.accept().await.unwrap();
        let request = read_tpkt(&mut peer).await;
        let protocols = u32::from_le_bytes(request[request.len() - 4..].try_into().unwrap());
        assert_eq!(protocols & 1, 0, "legacy TLS login advertised");
        assert_ne!(protocols & 2, 0, "CredSSP missing");
        (conn, peer)
    }

    #[tokio::test]
    async fn multiple_addresses_send_no_login_on_the_probe_and_pin_the_selected_route() {
        timeout(Duration::from_secs(5), async {
            let up = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let down = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = format!(
                "{},{}",
                down.local_addr().unwrap(),
                up.local_addr().unwrap()
            );
            drop(down);
            let profile = Profile::new(None, &address, "TEST\\fixture", "", "").unwrap();
            let selected = route(&profile.address).await.unwrap();
            assert_eq!(selected.peer, Some(up.local_addr().unwrap()));
            let (mut probe, _) = up.accept().await.unwrap();
            assert_eq!(probe.read(&mut [0; 1]).await.unwrap(), 0);
            let conn = connect(
                &profile,
                selected,
                Zeroizing::new("fixture".into()),
                (1280, 800),
            )
            .unwrap();
            let (mut session, _) = up.accept().await.unwrap();
            let request = read_tpkt(&mut session).await;
            assert!(!request.is_empty());
            assert_eq!(conn.handle.peer.get(), Some(&up.local_addr().unwrap()));
            conn.handle.stop();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn closing_during_handshake_drops_the_socket() {
        timeout(Duration::from_secs(8), async {
            let (mut conn, mut peer) = local_client().await;
            conn.handle.stop();
            assert!(conn.notices.next().await.is_none());
            assert_eq!(peer.read(&mut [0]).await.unwrap(), 0);
        })
        .await
        .unwrap();
    }

    fn local_tls() -> (tokio_rustls::TlsAcceptor, Vec<u8>) {
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
        let key = rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der());
        let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.cert.der().clone()], key.into())
        .unwrap();
        (
            tokio_rustls::TlsAcceptor::from(Arc::new(tls)),
            cert.cert.der().to_vec(),
        )
    }

    // Inspect the actual MCS Connect Initial on loopback. Only this fixture
    // selects TLS without NLA so it can stop before any Windows logon.
    #[tokio::test]
    async fn windows_audio_advertises_both_static_channels_only_when_requested() {
        let (acceptor, leaf) = local_tls();
        for audio in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let mut profile = Profile::new(None, &addr.to_string(), "fixture", "", "").unwrap();
            profile.audio = audio;
            let expected = leaf.clone();
            let config = client_options((1280, 800), &profile, &Default::default())
                .with_destination(Destination::from_parts("127.0.0.1", addr.port()))
                .with_credssp(false)
                .with_tls(true)
                .with_username("fixture")
                .with_password("fixture")
                .with_certificate_validation_callback(Arc::new(move |der, _, _| der == expected))
                .build()
                .unwrap();
            let (tx, _rx) = output_channel(16);
            let client = RdpClient::new(config, tx);
            let server = async {
                let (mut peer, _) = listener.accept().await.unwrap();
                read_tpkt(&mut peer).await;
                peer.write_all(&[3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 2, 0, 8, 0, 1, 0, 0, 0])
                    .await
                    .unwrap();
                let mut tls = acceptor.accept(peer).await.unwrap();
                let data = read_tpkt(&mut tls).await;
                assert_eq!(&data[..3], &[2, 0xf0, 0x80]);
                let mcs =
                    ironrdp_core::decode::<ironrdp_pdu::mcs::ConnectInitial>(&data[3..]).unwrap();
                let network = mcs
                    .conference_create_request
                    .into_gcc_blocks()
                    .network
                    .unwrap();
                for name in ["rdpsnd", "rdpdr"] {
                    assert_eq!(
                        network
                            .channels
                            .iter()
                            .filter(|c| c.name.as_str() == Some(name))
                            .count(),
                        usize::from(audio),
                        "{name}"
                    );
                }
            };
            tokio::select! {
                result=timeout(Duration::from_secs(10),server)=>result.unwrap(),
                _=client.run()=>panic!("connection ended before channel negotiation"),
            }
        }
    }

    // This fixture ends at TLS. No Windows server or real credentials.
    #[tokio::test]
    async fn self_signed_certificate_requires_a_fresh_decision_for_each_connection() {
        let (acceptor, _) = local_tls();
        for allow in [true, false] {
            timeout(Duration::from_secs(12), async {
                let (mut conn, mut peer) = local_client().await;
                // X.224 Connection Confirm, selected protocol HYBRID.
                peer.write_all(&[3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 2, 0, 8, 0, 2, 0, 0, 0])
                    .await
                    .unwrap();
                let (result, ()) = tokio::join!(acceptor.accept(peer), async {
                    let Some(EventNotice::Certificate(challenge)) = conn.notices.next().await
                    else {
                        panic!("missing trust prompt")
                    };
                    assert!(
                        challenge.description.contains("SHA-256")
                            && challenge.description.contains("127.0.0.1:")
                    );
                    challenge.reply.send(allow).unwrap();
                });
                assert_eq!(result.is_ok(), allow);
                drop(result);
                assert!(conn.notices.next().await.is_none());
                if !allow {
                    assert!(conn.handle.failure().unwrap().contains("证书"))
                }
            })
            .await
            .unwrap();
        }
    }
}
