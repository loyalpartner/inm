//! Everything that draws.
//!
//! Split out of `main.rs`, which had grown to 2800 lines with more than half
//! of it rendering — the state machine and the widgets that show it were
//! interleaved to the point where neither could be read on its own. The
//! `Workspace` methods here are the same ones as before, just grouped by
//! what they draw.

mod chrome;
mod clipboard;
mod console;
mod direct;
mod fullscreen;
mod monitors;
mod overlays;
mod rdp;
mod tools;
mod vnc;
pub(crate) use tools::Tools;
mod remotes;
pub(crate) use direct::DirectDialog;
pub(crate) use fullscreen::{Fullscreen, FullscreenMenu};
pub(crate) use monitors::MonitorView;
pub(crate) use rdp::RdpSection;
pub(crate) use remotes::RemoteManager;

use gpui::{IntoElement, SharedString, Styled, div, px};

use crate::incus::{Status, VmId};
use crate::theme;

/// The sidebar's run-state dot. A transitional instance gets its own colour
/// rather than the stopped one — mid-boot is not "off".
pub(crate) fn status_dot(state: Status) -> impl IntoElement {
    div().size(px(6.0)).rounded_full().bg(match state {
        Status::Running => theme::running(),
        Status::Transitional => theme::accent(),
        Status::Stopped | Status::Other => theme::faint(),
    })
}

/// A stable gpui element id for a row/tab belonging to one instance.
pub(crate) fn element_id(id: &VmId, prefix: &str) -> SharedString {
    SharedString::from(format!(
        "{prefix}-{}:{}{}",
        id.project.len(),
        id.project,
        id.name
    ))
}
