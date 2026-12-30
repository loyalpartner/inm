//! Resource identity and presentation in the workspace. The Incus API
//! continues to use server-local VmIds. RDP and VNC tabs snapshot their target so
//! profile edits cannot silently retarget an established connection.
use crate::{VmId, Workspace, incus::Status, rdp::Profile};
use gpui::SharedString;
use std::sync::Arc;

#[derive(Clone, Eq, PartialEq)]
pub enum Resource {
    Incus { remote: SharedString, vm: VmId },
    Rdp(Arc<Profile>),
    Vnc(Arc<crate::vnc::Profile>),
}

impl Resource {
    pub fn protocol(&self) -> &'static str {
        match self {
            Self::Incus { .. } => "SPICE",
            Self::Rdp(_) => "RDP",
            Self::Vnc(_) => "VNC",
        }
    }

    pub fn name(&self) -> SharedString {
        match self {
            Self::Incus { vm, .. } => vm.name.clone(),
            Self::Vnc(p) => p.title().to_owned().into(),
            Self::Rdp(p) => p.title().to_owned().into(),
        }
    }
    pub fn group(&self) -> SharedString {
        match self {
            Self::Incus { remote, vm } => format!("Incus · {remote}/{}", vm.project).into(),
            Self::Vnc(p) if p.group.is_empty() => "VNC".into(),
            Self::Vnc(p) => format!("VNC · {}", p.group).into(),
            Self::Rdp(p) if p.group.is_empty() => "RDP".into(),
            Self::Rdp(p) => format!("RDP · {}", p.group).into(),
        }
    }
    pub fn detail(&self) -> SharedString {
        match self {
            Self::Incus { .. } => self.group(),
            Self::Vnc(p) => format!("{} · {}", self.group(), p.address).into(),
            Self::Rdp(p) => format!("{} · {} @ {}", self.group(), p.username, p.address).into(),
        }
    }
    pub fn element_id(&self, prefix: &str) -> SharedString {
        match self {
            Self::Incus { remote, vm } => {
                crate::ui::element_id(vm, &format!("{prefix}-incus-{}:{remote}", remote.len()))
            }
            Self::Vnc(p) => format!("{prefix}-vnc-{}", p.id).into(),
            Self::Rdp(p) => format!("{prefix}-rdp-{}", p.id).into(),
        }
    }
}

#[derive(Clone)]
pub struct Choice {
    pub id: Resource,
    pub state: Option<Status>,
}
impl Choice {
    pub fn available(&self) -> bool {
        matches!(self.state, None | Some(Status::Running))
    }
}

impl Workspace {
    pub fn incus_resource(&self, vm: &VmId) -> Resource {
        Resource::Incus {
            remote: self.incus.current_remote.clone(),
            vm: vm.clone(),
        }
    }

    /// A rename keeps its sessions. A replaced/removed server leaves live
    /// tabs detached from the now-reusable CLI name.
    pub fn rekey_remote(&mut self, old: &str, new: Option<&str>) {
        let replacement: SharedString = new
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{old} (旧 #{})", self.next_session))
            .into();
        for id in self
            .tabs
            .iter_mut()
            .map(|t| &mut t.id)
            .chain(self.connecting.iter_mut().map(|p| &mut p.id))
            .chain(self.active.iter_mut())
        {
            if let Resource::Incus { remote, .. } = id
                && remote.as_ref() == old
            {
                *remote = replacement.clone();
            }
        }
    }
}
