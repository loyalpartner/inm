//! spice-gtk decodes its wire codecs before emitting playback-data. The
//! pointer is borrowed for the signal only. Never wait for a device on the
//! shared GLib thread, even on format changes or console shutdown.
use crate::audio::{AudioStatus, Monitor};
use ironrdp_rdpsnd::{
    client::RdpsndClientHandler,
    pdu::{AudioFormat, WaveFormat},
};
use ironrdp_rdpsnd_native::cpal::RdpsndBackend;
use spice_client_glib::{ChannelEvent, PlaybackChannel, prelude::*};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
        mpsc::{self, SyncSender, TrySendError},
    },
};

// SPICE_AUDIO_FMT_S16 from spice/enums.h.
const S16: i32 = 1;
const MAX_PACKET: usize = 64 * 1024;

fn pcm(format: i32, channels: i32, rate: i32) -> Option<AudioFormat> {
    if format != S16 || !(1..=2).contains(&channels) || !(8000..=192000).contains(&rate) {
        return None;
    }
    let channels = channels as u16;
    let rate = rate as u32;
    Some(AudioFormat {
        format: WaveFormat::PCM,
        n_channels: channels,
        n_samples_per_sec: rate,
        n_block_align: channels * 2,
        n_avg_bytes_per_sec: rate * u32::from(channels) * 2,
        bits_per_sample: 16,
        data: None,
    })
}

struct Worker {
    sender: SyncSender<Vec<u8>>,
    delay: Arc<AtomicU32>,
}

impl Worker {
    fn start(format: AudioFormat, monitor: Monitor) -> std::io::Result<Self> {
        let (sender, receiver) = mpsc::sync_channel::<Vec<u8>>(4);
        let delay = Arc::<AtomicU32>::default();
        let latency = Arc::downgrade(&delay);
        std::thread::Builder::new()
            .name("inm-spice-audio".into())
            .spawn(move || {
                let mut output = RdpsndBackend::new();
                for samples in receiver {
                    // A stopped/replaced stream must not play its queued tail.
                    if latency.strong_count() == 0 {
                        break;
                    }
                    if !monitor.audible() {
                        continue;
                    }
                    output.wave(&format, 0, samples.into());
                    if let Some(ms) = latency.upgrade() {
                        ms.store(
                            output.playback_latency().as_millis().min(1000) as u32,
                            Ordering::Relaxed,
                        );
                    }
                }
            })?;
        Ok(Self { sender, delay })
    }
}

struct Stream {
    format: AudioFormat,
    worker: Option<Worker>,
}

impl Stream {
    fn write(&mut self, pcm: &[u8], monitor: &Monitor) {
        let frame_bytes = usize::from(self.format.n_block_align);
        if pcm.is_empty() || pcm.len() > MAX_PACKET || !pcm.len().is_multiple_of(frame_bytes) {
            return;
        }
        // Muted consoles need neither a worker nor a host output stream.
        if !monitor.receive(pcm, true) {
            self.worker = None;
            return;
        }
        let worker = match &mut self.worker {
            Some(worker) => worker,
            None => {
                let Ok(worker) = Worker::start(self.format.clone(), monitor.clone()) else {
                    monitor.reset(AudioStatus::Failed);
                    return;
                };
                self.worker.insert(worker)
            }
        };
        // Drop on overflow instead of blocking the shared GLib thread.
        if let Err(TrySendError::Disconnected(_)) = worker.sender.try_send(pcm.to_vec()) {
            monitor.reset(AudioStatus::Failed);
        }
    }
}

pub(super) struct Playback {
    monitor: Monitor,
    stream: RefCell<Option<Stream>>,
    channel: glib::WeakRef<PlaybackChannel>,
    open: Cell<bool>,
}

impl Playback {
    pub(super) fn new(monitor: Monitor) -> Rc<Self> {
        Rc::new(Self {
            monitor,
            stream: Default::default(),
            channel: glib::WeakRef::new(),
            open: Cell::new(false),
        })
    }

    fn active(&self, channel: &PlaybackChannel) -> bool {
        self.open.get() && self.current(channel)
    }

    fn current(&self, channel: &PlaybackChannel) -> bool {
        self.channel.upgrade().as_ref() == Some(channel)
    }

    pub(super) fn remove(&self, channel: &PlaybackChannel) {
        if self.current(channel) {
            self.channel.set(None);
            self.stop(AudioStatus::NoChannel);
        }
    }

    fn stop(&self, status: AudioStatus) {
        self.stream.borrow_mut().take();
        self.monitor.reset(status);
    }

    pub(super) fn attach(self: &Rc<Self>, channel: &PlaybackChannel) {
        self.open.set(true);
        self.channel.set(Some(channel));
        self.stop(AudioStatus::Idle);
        let audio = self.clone();
        channel.connect_playback_start(move |channel, format, channels, rate| {
            if !audio.active(channel) {
                return;
            }
            audio.stop(AudioStatus::Idle);
            let Some(format) = pcm(format, channels, rate) else {
                audio.monitor.reset(AudioStatus::Unsupported);
                return;
            };
            audio.monitor.set_remote_mute(channel.is_muted());
            *audio.stream.borrow_mut() = Some(Stream {
                format,
                worker: None,
            });
        });
        let audio = self.clone();
        // The generated Rust binding omits this signal's gpointer parameter.
        channel.connect_local("playback-data", false, move |args| {
            let channel = args[0].get::<PlaybackChannel>().ok()?;
            if !audio.active(&channel) {
                return None;
            }
            let ptr = args[1].get::<glib::Pointer>().ok()?;
            let len = usize::try_from(args[2].get::<i32>().ok()?).ok()?;
            if !ptr.is_null()
                && (1..=MAX_PACKET).contains(&len)
                && let Some(stream) = audio.stream.borrow_mut().as_mut()
            {
                // SAFETY: SpicePlaybackChannel supplies len readable bytes until
                // this signal returns. Only an owned copy crosses threads.
                let data = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) };
                stream.write(data, &audio.monitor);
            }
            None
        });
        let audio = self.clone();
        channel.connect_playback_get_delay(move |channel| {
            if audio.active(channel) {
                let ms = audio
                    .stream
                    .borrow()
                    .as_ref()
                    .and_then(|s| s.worker.as_ref())
                    .map_or(0, |s| s.delay.load(Ordering::Relaxed));
                channel.set_delay(if audio.monitor.audible() { ms } else { 0 });
            }
        });
        let audio = self.clone();
        channel.connect_mute_notify(move |channel| {
            if audio.active(channel) {
                audio.monitor.set_remote_mute(channel.is_muted());
            }
        });
        let audio = self.clone();
        channel.connect_playback_stop(move |channel| {
            if audio.active(channel) {
                audio.stop(AudioStatus::Idle);
            }
        });
        let audio = self.clone();
        channel.connect_channel_event(move |channel, event| {
            if !audio.current(channel) {
                return;
            }
            // The same channel can open again after switching servers.
            // Discard late playback callbacks until that explicit transition.
            match event {
                ChannelEvent::Opened => {
                    if !audio.open.replace(true) {
                        audio.monitor.reset(AudioStatus::Idle);
                    }
                }
                ChannelEvent::None => {}
                _ => {
                    audio.open.set(false);
                    audio.stop(match event {
                        ChannelEvent::Closed | ChannelEvent::Switching => AudioStatus::NoChannel,
                        _ => AudioStatus::Failed,
                    });
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spice_client_glib::{Channel, ChannelType, Session};

    #[test]
    fn validates_spice_frames_and_bounds_pending_audio() {
        for args in [
            (0, 2, 48000),
            (S16, 0, 48000),
            (S16, 3, 44100),
            (S16, 2, -1),
            (S16, 2, 192001),
        ] {
            assert!(pcm(args.0, args.1, args.2).is_none());
        }
        let format = pcm(S16, 2, 48000).unwrap();
        assert_eq!(format.n_avg_bytes_per_sec, 192000);
        assert_eq!(pcm(S16, 1, 44100).unwrap().n_block_align, 2);
        let (sender, rx) = mpsc::sync_channel(1);
        let mut stream = Stream {
            format,
            worker: None,
        };
        let monitor = Monitor::spice();
        monitor.reset(AudioStatus::Idle);
        stream.write(&[1; 4], &monitor);
        assert!(rx.try_recv().is_err());
        assert!(stream.worker.is_none());
        assert!(monitor.toggle().unwrap());
        stream.worker = Some(Worker {
            sender,
            delay: Default::default(),
        });
        stream.write(&[0; 3], &monitor);
        stream.write(&vec![0; MAX_PACKET + 4], &monitor);
        assert!(rx.try_recv().is_err());
        stream.write(&[1; 4], &monitor);
        stream.write(&[2; 4], &monitor);
        assert_eq!(rx.try_recv().unwrap(), [1; 4]);
        assert!(rx.try_recv().is_err());
        assert_eq!(monitor.status(), AudioStatus::Receiving);
        drop(rx);
        stream.write(&[1; 4], &monitor);
        assert_eq!(monitor.status(), AudioStatus::Failed);
    }

    fn playback_channel() -> (Session, PlaybackChannel) {
        let session = Session::new();
        session.set_enable_audio(true);
        let channel = Channel::new(&session, ChannelType::Playback as i32, 0)
            .downcast::<PlaybackChannel>()
            .unwrap();
        (session, channel)
    }

    #[test]
    fn late_spice_packets_cannot_reopen_a_closed_channel() {
        let (session, channel) = playback_channel();
        let monitor = Monitor::spice();
        let playback = Playback::new(monitor.clone());
        playback.attach(&channel);
        channel.emit_by_name::<()>("channel-event", &[&ChannelEvent::Closed]);
        channel.emit_by_name::<()>("playback-stop", &[]);
        channel.emit_by_name::<()>("playback-start", &[&S16, &2i32, &48000i32]);
        assert_eq!(monitor.status(), AudioStatus::NoChannel);
        channel.emit_by_name::<()>("channel-event", &[&ChannelEvent::Opened]);
        assert_eq!(monitor.status(), AudioStatus::LocalMute);
        session.disconnect();
    }

    #[test]
    fn spice_playback_signals_follow_the_current_channel() {
        let (session, first) = playback_channel();
        let monitor = Monitor::spice();
        let audio = Playback::new(monitor.clone());
        audio.attach(&first);
        assert_eq!(monitor.status(), AudioStatus::LocalMute);
        first.emit_by_name::<()>("playback-start", &[&S16, &2i32, &48000i32]);
        assert!(monitor.toggle().unwrap());
        let mut silence = [0_u8; 3840];
        let ptr: glib::Pointer = silence.as_mut_ptr().cast();
        let send =
            |ch: &PlaybackChannel, len: i32| ch.emit_by_name::<()>("playback-data", &[&ptr, &len]);
        send(&first, -1);
        send(&first, 3);
        assert_eq!(monitor.status(), AudioStatus::Idle);
        send(&first, 3840);
        assert_eq!(monitor.status(), AudioStatus::Silence);
        first.emit_by_name::<()>("playback-stop", &[]);
        assert_eq!(monitor.status(), AudioStatus::Idle);
        first.emit_by_name::<()>("playback-start", &[&S16, &0i32, &48000i32]);
        assert_eq!(monitor.status(), AudioStatus::Unsupported);
        let (next, replacement) = playback_channel();
        audio.attach(&replacement);
        audio.remove(&first);
        first.emit_by_name::<()>("playback-start", &[&S16, &2i32, &48000i32]);
        send(&first, 3840);
        assert_eq!(monitor.status(), AudioStatus::Idle);
        audio.remove(&replacement);
        assert_eq!(monitor.status(), AudioStatus::NoChannel);
        session.disconnect();
        next.disconnect();
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "uses the host output device for a silent SPICE smoke test"]
    fn silent_spice_playback_on_host() {
        let (session, channel) = playback_channel();
        let monitor = Monitor::spice();
        let playback = Playback::new(monitor.clone());
        playback.attach(&channel);
        channel.emit_by_name::<()>("playback-start", &[&S16, &2i32, &48000i32]);
        let mut silence = [0u8; 3840];
        let ptr: glib::Pointer = silence.as_mut_ptr().cast();
        for audible in [true, false, true] {
            assert_eq!(monitor.toggle().unwrap(), audible);
            for _ in 0..70 {
                channel.emit_by_name::<()>("playback-data", &[&ptr, &3840i32]);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let expected = if audible {
                AudioStatus::Silence
            } else {
                AudioStatus::LocalMute
            };
            assert_eq!(monitor.status(), expected);
            assert_eq!(
                playback.stream.borrow().as_ref().unwrap().worker.is_some(),
                audible
            );
        }
        channel.emit_by_name::<()>("playback-stop", &[]);
        session.disconnect();
    }
}
