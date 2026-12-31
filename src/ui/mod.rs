//! Workspace views and shared controls.

mod chrome;
mod clipboard;
mod console;
mod direct;
mod fullscreen;
mod input;
mod lan;
pub(crate) use lan::LanPanel;
mod monitors;
mod overlays;
mod rdp;
mod remotes;
mod sidebar;
mod tools;
mod vnc;

pub(crate) use direct::DirectDialog;
pub(crate) use fullscreen::{Fullscreen, FullscreenMenu};
use input::input_text;
pub(crate) use monitors::MonitorView;
pub(crate) use remotes::RemoteManager;
pub(crate) use sidebar::SidebarMenu;
pub(crate) use tools::Tools;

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
