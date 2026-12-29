//! Negotiate audio over the reliable static RDPSND channel. Keep the
//! native decoder and output device, and expose only session-level state.
use ironrdp_client::config::ConfigBuilder;
use ironrdp_propertyset::PropertySet;
use ironrdp_rdpsnd::{
    client::{Rdpsnd, RdpsndClientHandler},
    pdu::{AudioFormat, AudioFormatFlags, PitchPdu, QualityMode, VolumePdu, WaveFormat},
};
use ironrdp_rdpsnd_native::cpal::RdpsndBackend;
use std::{
    borrow::Cow,
    time::{Duration, Instant},
};

use crate::audio::{AudioStatus, Monitor};

pub(super) fn configure(monitor: &Monitor, enabled: bool) -> ConfigBuilder {
    let mut properties = PropertySet::new();
    properties.insert("audiomode", if enabled { 0_i64 } else { 2_i64 });
    properties.insert("audiocapturemode", 0_i64);
    let builder = ConfigBuilder::from_property_set(&properties)
        .expect("fixed RDP audio properties")
        // Windows expects RDPDR alongside RDPSND. No devices are shared.
        .with_rdpdr(enabled)
        .with_drive_redirection(Default::default())
        .with_ports(false)
        .with_printers(false);
    if !enabled {
        monitor.reset(AudioStatus::Disabled);
        return builder;
    }
    let monitor = monitor.clone();
    builder.with_static_channel(move |_| {
        monitor.reset(AudioStatus::Waiting);
        let backend = Playback {
            native: RdpsndBackend::new(),
            monitor: monitor.clone(),
        };
        let start = Instant::now();
        Some(
            Rdpsnd::new(Box::new(backend))
                .with_quality_mode(QualityMode::Dynamic)
                .with_clock(Box::new(move || start.elapsed())),
        )
    })
}

#[derive(Debug)]
struct Playback {
    native: RdpsndBackend,
    monitor: Monitor,
}

impl RdpsndClientHandler for Playback {
    fn get_flags(&self) -> AudioFormatFlags {
        self.native.get_flags()
    }
    fn get_formats(&self) -> &[AudioFormat] {
        self.native.get_formats()
    }
    fn choose_formats(&self, offered: &[AudioFormat]) -> Vec<AudioFormat> {
        let mut formats = self.native.choose_formats(offered);
        // Prefer uncompressed stereo supported by the local backend. Keep
        // the negotiated alternatives on servers without standard PCM.
        let standard = |f: &AudioFormat| {
            f.format == WaveFormat::PCM
                && f.bits_per_sample == 16
                && f.n_channels == 2
                && matches!(f.n_samples_per_sec, 44100 | 48000)
        };
        if formats.iter().any(standard) {
            formats.retain(standard);
        }
        self.monitor.reset(if formats.is_empty() {
            AudioStatus::Unsupported
        } else {
            AudioStatus::Idle
        });
        formats
    }
    fn wave(&mut self, format: &AudioFormat, ts: u32, data: Cow<'_, [u8]>) {
        let pcm16 = format.format == WaveFormat::PCM && format.bits_per_sample == 16;
        if self.monitor.receive(&data, pcm16) {
            self.native.wave(format, ts, data);
        }
    }
    fn playback_latency(&self) -> Duration {
        self.native.playback_latency()
    }
    fn set_volume(&mut self, volume: VolumePdu) {
        self.monitor
            .set_remote_mute(volume.volume_left == 0 && volume.volume_right == 0);
        self.native.set_volume(volume);
    }
    fn set_pitch(&mut self, pitch: PitchPdu) {
        self.native.set_pitch(pitch);
    }
    fn close(&mut self) {
        self.native.close();
        self.monitor.stopped();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironrdp_rdpsnd::pdu::{
        ServerAudioFormatPdu, ServerAudioOutputPdu as Pdu, TrainingPdu, Version, Wave2Pdu,
    };
    use ironrdp_svc::SvcProcessor;

    #[test]
    fn negotiated_output_reports_real_channel_progress() {
        let monitor = Monitor::default();
        let backend = Playback {
            native: RdpsndBackend::new(),
            monitor: monitor.clone(),
        };
        let pcm = backend
            .get_formats()
            .iter()
            .find(|f| {
                f.format == WaveFormat::PCM && f.n_channels == 2 && f.n_samples_per_sec == 48000
            })
            .unwrap()
            .clone();
        let mut channel = Rdpsnd::new(Box::new(backend));
        let mut send = |pdu: Pdu<'_>| {
            channel
                .process(&ironrdp_core::encode_vec(&pdu).unwrap())
                .unwrap()
        };
        assert_eq!(monitor.status(), AudioStatus::Waiting);
        assert_eq!(
            send(Pdu::AudioFormat(ServerAudioFormatPdu {
                version: Version::V8,
                formats: vec![pcm]
            }))
            .len(),
            2
        );
        assert_eq!(monitor.status(), AudioStatus::Idle);
        assert_eq!(
            send(Pdu::Training(TrainingPdu {
                timestamp: 1,
                data: vec![0; 32]
            }))
            .len(),
            1
        );
        let samples = [0_u8; 3840];
        assert_eq!(
            send(Pdu::Wave2(Wave2Pdu {
                timestamp: 2,
                format_no: 0,
                block_no: 1,
                audio_timestamp: 0,
                data: Cow::Borrowed(&samples)
            }))
            .len(),
            1
        );
        assert_eq!(monitor.status(), AudioStatus::Silence);
        send(Pdu::Volume(VolumePdu {
            volume_left: 0,
            volume_right: 0,
        }));
        assert_eq!(monitor.status(), AudioStatus::Muted);
        send(Pdu::Volume(VolumePdu {
            volume_left: u16::MAX,
            volume_right: u16::MAX,
        }));
        send(Pdu::Close);
        assert_eq!(monitor.status(), AudioStatus::Idle);
        send(Pdu::AudioFormat(ServerAudioFormatPdu {
            version: Version::V8,
            formats: vec![],
        }));
        assert_eq!(monitor.status(), AudioStatus::Unsupported);
    }
}
