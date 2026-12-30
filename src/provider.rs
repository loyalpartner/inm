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
    // Prefer the provider for cross-provider collisions, then the address,
    // account or project. An abbreviated hint must still distinguish peers.
    fn qualifiers(&self) -> [&str; 3] {
        match self {
            Self::Incus { remote, vm } => ["Incus", remote, &vm.project],
            Self::Rdp(p) => ["RDP", &p.address, &p.username],
            Self::Vnc(p) => ["VNC", &p.address, &p.group],
        }
    }

    pub fn name_hints<'a>(items: impl Iterator<Item = &'a Self>) -> Vec<Option<SharedString>> {
        use std::collections::HashMap;
        let mut groups = HashMap::<String, Vec<_>>::new();
        let mut hints = Vec::new();
        for id in items {
            groups
                .entry(id.name().to_lowercase())
                .or_default()
                .push((hints.len(), id));
            hints.push(None);
        }
        for group in groups.values().filter(|group| group.len() > 1) {
            let mut counts = HashMap::new();
            let mut pairs = HashMap::new();
            for (_, id) in group {
                let labels = id.qualifiers();
                *pairs.entry((labels[1], labels[2])).or_insert(0) += 1;
                for label in labels {
                    *counts.entry(label).or_insert(0) += 1;
                }
            }
            for (position, &(index, id)) in group.iter().enumerate() {
                let [kind, first, second] = id.qualifiers();
                let label = [kind, first, second]
                    .into_iter()
                    .find(|s| !s.is_empty() && counts[s] == 1)
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        if pairs[&(first, second)] > 1 || second.is_empty() {
                            format!("#{} {kind}", position + 1)
                        } else {
                            match id {
                                Self::Incus { .. } => format!("{first}/{second}"),
                                Self::Rdp(_) => format!("{second}@{first}"),
                                Self::Vnc(_) => format!("{second} · {first}"),
                            }
                        }
                    });
                hints[index] = Some(label.into());
            }
        }
        hints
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
    pub location: Option<SharedString>,
}
impl Choice {
    pub fn direct(id: Resource) -> Self {
        Self {
            id,
            state: None,
            location: None,
        }
    }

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
