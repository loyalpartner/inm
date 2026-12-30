//! In-memory, bounded session history. Events are fixed labels. Never record
//! login information, key events, clipboard data or protocol payloads.
use crate::{ConsoleTab, Resource, Workspace};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub(crate) struct Event {
    pub at: Instant,
    pub serial: u64,
    pub protocol: &'static str,
    pub text: &'static str,
}

#[derive(Default)]
pub(crate) struct History(VecDeque<Event>);
impl History {
    pub(crate) fn log(&mut self, serial: u64, id: &Resource, text: &'static str) {
        if self.0.len() >= 64 {
            self.0.pop_front();
        }
        self.0.push_back(Event {
            at: Instant::now(),
            serial,
            protocol: id.protocol(),
            text,
        });
    }
    pub(crate) fn recent(&self) -> impl Iterator<Item = &Event> {
        self.0.iter().rev()
    }
}

pub(crate) fn elapsed(d: Duration) -> String {
    let secs = d.as_secs();
    format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

#[derive(Default)]
pub(crate) struct Frames(VecDeque<Instant>);
impl Frames {
    pub fn delivered(&mut self) {
        let now = Instant::now();
        while self
            .0
            .front()
            .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(1))
            || self.0.len() >= 240
        {
            self.0.pop_front();
        }
        self.0.push_back(now);
    }
    fn fps(&self) -> usize {
        self.0
            .iter()
            .rev()
            .take_while(|t| t.elapsed() < Duration::from_secs(1))
            .count()
    }
}
impl ConsoleTab {
    pub(crate) fn phase(&self) -> &'static str {
        if self.restored {
            "尚未连接"
        } else if self.disconnected.is_some() {
            "已断开"
        } else if self.challenge.is_some() {
            "等待确认证书"
        } else if self.reconnecting.is_some() {
            "重连中"
        } else if self.frame.is_some() {
            "已连接"
        } else {
            "等待首帧"
        }
    }
    pub(crate) fn metrics(&self) -> [String; 3] {
        let q = self.quality;
        let fps = if self.frame.is_none() {
            None
        } else if !matches!(self.id, Resource::Rdp(_)) {
            Some(self.frames.fps() as u32)
        } else {
            q.fps
        };
        [
            fps.map_or_else(|| "—".into(), |v| format!("{v} fps")),
            q.rtt_ms.map_or_else(|| "—".into(), |v| format!("{v} ms")),
            q.bandwidth_kbps.map_or_else(
                || "—".into(),
                |v| format!("{:.1} Mb/s", f64::from(v) / 1000.),
            ),
        ]
    }
}

impl Workspace {
    /// Track the last sample per session. Changing focus is not an audio event.
    pub(crate) fn record_audio_changes(&mut self) -> bool {
        let mut active_changed = false;
        for tab in &mut self.tabs {
            if matches!(tab.id, Resource::Vnc(_)) {
                continue;
            }
            let status = tab.frame.as_ref().map(|_| tab.handle.audio.status());
            if tab.last_audio == status {
                continue;
            }
            tab.last_audio = status;
            if let Some(status) = status {
                self.history.log(tab.serial, &tab.id, status.label());
            }
            active_changed |= self.active.as_ref() == Some(&tab.id);
        }
        active_changed
    }

    pub(crate) fn log_session(&mut self, serial: u64, text: &'static str) {
        if let Some(t) = self.tabs.iter().find(|t| t.serial == serial) {
            self.history.log(serial, &t.id, text);
        }
    }
}
