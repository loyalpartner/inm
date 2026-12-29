//! Per-console output policy and activity. Audio samples never enter UI state.
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum AudioStatus {
    #[default]
    Waiting,
    Disabled,
    NoChannel,
    Failed,
    LocalMute,
    Idle,
    Unsupported,
    Muted,
    Silence,
    Receiving,
}

impl AudioStatus {
    pub(crate) fn unavailable(self) -> bool {
        matches!(
            self,
            Self::Disabled | Self::NoChannel | Self::Failed | Self::Unsupported
        )
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Disabled => "未启用声音",
            Self::NoChannel => "无音频通道",
            Self::Failed => "音频连接失败",
            Self::LocalMute => "已静音",
            Self::Waiting => "等待音频协商",
            Self::Idle => "等待音频数据",
            Self::Unsupported => "音频格式不兼容",
            Self::Muted => "远端音量为零",
            Self::Silence => "收到静音数据",
            Self::Receiving => "正在接收音频",
        }
    }
}

#[derive(Debug, Default)]
struct Activity {
    negotiation: AudioStatus,
    muted: bool,
    local_mute: bool,
    last_packet: Option<Instant>,
    last_signal: Option<Instant>,
}

impl Activity {
    fn audible(&self) -> bool {
        !self.local_mute && !self.muted && !self.negotiation.unavailable()
    }

    fn clear_samples(&mut self) {
        self.last_packet = None;
        self.last_signal = None;
    }

    fn status(&self) -> AudioStatus {
        let recent = |at: Option<Instant>| at.is_some_and(|t| t.elapsed() < Duration::from_secs(2));
        if self.negotiation.unavailable() {
            self.negotiation
        } else if self.local_mute {
            AudioStatus::LocalMute
        } else if self.muted {
            AudioStatus::Muted
        } else if recent(self.last_signal) {
            AudioStatus::Receiving
        } else if recent(self.last_packet) {
            AudioStatus::Silence
        } else {
            self.negotiation
        }
    }
}

#[derive(Debug, Default, Clone)]
pub(crate) struct Monitor(Arc<Mutex<Activity>>);

impl Monitor {
    pub(crate) fn status(&self) -> AudioStatus {
        self.0.lock().unwrap().status()
    }

    pub(crate) fn spice() -> Self {
        Self(Arc::new(Mutex::new(Activity {
            local_mute: true,
            negotiation: AudioStatus::NoChannel,
            ..Default::default()
        })))
    }

    pub(crate) fn reset(&self, status: AudioStatus) {
        let mut state = self.0.lock().unwrap();
        *state = Activity {
            negotiation: status,
            local_mute: state.local_mute,
            ..Default::default()
        };
    }

    pub(crate) fn set_remote_mute(&self, muted: bool) {
        let mut state = self.0.lock().unwrap();
        if state.muted != muted {
            state.muted = muted;
            state.clear_samples();
        }
    }

    pub(crate) fn toggle(&self) -> Result<bool, &'static str> {
        let mut state = self.0.lock().unwrap();
        match state.negotiation {
            AudioStatus::Disabled => return Err("请在 RDP 配置中选择「在本机播放」，然后重新连接"),
            AudioStatus::NoChannel => {
                return Err("未检测到 SPICE 播放通道，请检查虚拟声卡和 SPICE 音频配置");
            }
            AudioStatus::Unsupported => return Err("音频格式不兼容，请检查远端音频输出格式"),
            AudioStatus::Failed => return Err("音频连接失败，请重新连接控制台"),
            _ => {}
        }
        state.local_mute = !state.local_mute;
        state.clear_samples();
        Ok(!state.local_mute)
    }

    /// Suppress audio at the session boundary, leaving other sessions and
    /// the host system volume untouched.
    pub(crate) fn receive(&self, data: &[u8], pcm16: bool) -> bool {
        if data.is_empty() {
            return false;
        }
        let mut state = self.0.lock().unwrap();
        if !state.audible() {
            return false;
        }
        let now = Instant::now();
        state.last_packet = Some(now);
        if !pcm16 || data.iter().any(|&b| b != 0) {
            state.last_signal = Some(now);
        }
        true
    }

    pub(crate) fn audible(&self) -> bool {
        self.0.lock().unwrap().audible()
    }

    pub(crate) fn stopped(&self) {
        self.0.lock().unwrap().clear_samples();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn status_is_per_session_and_expires_after_silence() {
        let mut activity = Activity {
            negotiation: AudioStatus::Idle,
            ..Default::default()
        };
        let stale = Instant::now() - Duration::from_secs(3);
        activity.last_signal = Some(Instant::now());
        assert_eq!(activity.status(), AudioStatus::Receiving);
        activity.last_signal = Some(stale);
        activity.last_packet = Some(Instant::now());
        assert_eq!(activity.status(), AudioStatus::Silence);
        activity.last_packet = Some(stale);
        assert_eq!(activity.status(), AudioStatus::Idle);
        assert_eq!(Monitor::default().status(), AudioStatus::Waiting);
    }

    #[test]
    fn unmute_waits_for_fresh_samples() {
        let audio = Monitor::spice();
        audio.reset(AudioStatus::Idle);
        assert!(!audio.receive(&[1, 0], true));
        assert!(audio.toggle().unwrap());
        assert_eq!(audio.status(), AudioStatus::Idle);
        assert!(audio.receive(&[1, 0], true));
        audio.set_remote_mute(true);
        audio.set_remote_mute(false);
        assert_eq!(audio.status(), AudioStatus::Idle);
        assert!(audio.receive(&[0, 0], true));
        assert!(!audio.toggle().unwrap());
        assert!(audio.toggle().unwrap());
        assert_eq!(audio.status(), AudioStatus::Idle);
    }

    #[test]
    fn local_mute_is_independent_and_survives_stream_restarts() {
        let spice = Monitor::spice();
        let rdp = Monitor::default();
        assert!(spice.toggle().is_err());
        spice.reset(AudioStatus::Idle);
        assert!(!spice.receive(&[1, 0], true));
        assert!(rdp.receive(&[1, 0], true));
        assert_eq!(spice.status(), AudioStatus::LocalMute);
        assert!(spice.toggle().unwrap());
        spice.reset(AudioStatus::Idle);
        assert!(spice.receive(&[1, 0], true));
        spice.set_remote_mute(true);
        assert_eq!(spice.status(), AudioStatus::Muted);
        assert!(!rdp.toggle().unwrap());
        assert!(!rdp.receive(&[1, 0], true));
        spice.set_remote_mute(false);
        assert!(spice.receive(&[1, 0], true));
        rdp.reset(AudioStatus::Waiting);
        assert_eq!(rdp.status(), AudioStatus::LocalMute);
    }
}
