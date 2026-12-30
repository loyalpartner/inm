//! One navigation model for the sidebar and quick open. Session identity and
//! provider-specific commands remain with their respective providers.
use crate::{
    Resource, VmId, Workspace,
    profiles::{self, ProfileLock},
    rdp::Profile,
    vnc,
};
use gpui::Context;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashSet},
    fs,
    path::Path,
    sync::Arc,
};
use uuid::Uuid;

#[derive(Default, Clone, Copy, Eq, PartialEq, Hash)]
pub(crate) enum Source {
    #[default]
    All,
    Incus,
    Rdp,
    Vnc,
}

#[derive(Default, Clone, Copy, Eq, PartialEq)]
pub(crate) enum View {
    #[default]
    Browse,
    Favorites,
    Recent,
}

#[derive(Default)]
pub(crate) struct Navigation {
    pub source: Source,
    pub view: View,
    pub activity: Activity,
    pub collapsed: HashSet<(Source, String)>,
    config: Option<std::path::PathBuf>,
    write: Option<gpui::Task<()>>,
}

// UUIDs deserialize directly from v0.4.0's rdp-activity.json. Never persist
// the RDP address/account or a copy of the Incus remote configuration.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(crate) enum Key {
    Rdp(Uuid),
    Vnc {
        vnc: Uuid,
    },
    Incus {
        remote: String,
        endpoint: [u8; 32],
        project: String,
        name: String,
    },
}

impl Source {
    pub fn includes(self, key: &Key) -> bool {
        matches!(
            (self, key),
            (Self::All, _)
                | (Self::Incus, Key::Incus { .. })
                | (Self::Rdp, Key::Rdp(_))
                | (Self::Vnc, Key::Vnc { .. })
        )
    }
}

const LIMIT: usize = 10;
#[derive(Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Activity {
    pub favorites: BTreeSet<Key>,
    pub recent: Vec<Key>,
}

pub(crate) enum Change {
    Favorite(Key, bool),
    Connected(Arc<Profile>),
    Console(Key),
    ClearRecent(Source),
    VncConnected(Arc<vnc::Profile>),
    Forget(Key),
    RenameRemote {
        old: String,
        endpoint: [u8; 32],
        new: Option<String>,
    },
    RenameVm(Key, String),
}

impl Activity {
    fn read_file(profiles: &Path) -> Result<Self, String> {
        for name in ["navigation.json", "rdp-activity.json"] {
            match fs::read(profiles.with_file_name(name)) {
                Ok(data) => {
                    return serde_json::from_slice(&data)
                        .map_err(|_| format!("{name} 格式无效，已保留原文件"));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        Ok(Self::default())
    }

    pub fn load(path: &Path, items: &[Profile]) -> Result<Self, String> {
        let mut activity = Self::read_file(path)?;
        activity.retain_profiles(items);
        Ok(activity)
    }

    pub fn retain_profiles(&mut self, items: &[Profile]) {
        let ids: HashSet<_> = items.iter().map(|p| p.id).collect();
        let valid = |key: &Key| !matches!(key, Key::Rdp(id) if !ids.contains(id));
        self.favorites.retain(valid);
        self.recent.retain(valid);
        self.normalize();
    }

    fn retain_vnc(&mut self, items: &[vnc::Profile]) {
        let ids: HashSet<_> = items.iter().map(|p| p.id).collect();
        let valid = |k: &Key| !matches!(k,Key::Vnc{vnc} if !ids.contains(vnc));
        self.favorites.retain(valid);
        self.recent.retain(valid);
    }

    fn normalize(&mut self) {
        let mut seen = BTreeSet::new();
        self.recent.retain(|k| seen.insert(k.clone()));
        self.recent.truncate(LIMIT);
    }

    pub fn recent_index(&self, key: &Key) -> Option<usize> {
        self.recent.iter().position(|entry| entry == key)
    }

    fn visit(&mut self, key: Key) {
        self.recent.retain(|k| *k != key);
        self.recent.insert(0, key);
        self.recent.truncate(LIMIT);
    }

    fn remap(&mut self, f: impl Fn(Key) -> Option<Key>) {
        self.favorites = std::mem::take(&mut self.favorites)
            .into_iter()
            .filter_map(&f)
            .collect();
        self.recent = std::mem::take(&mut self.recent)
            .into_iter()
            .filter_map(f)
            .collect();
        self.normalize();
    }

    // Serialize with profile edits. Merge into the latest file under the lock
    // so two windows can favorite different machines without losing either.
    fn update(profiles: &Path, change: Change) -> Result<Self, String> {
        let dir = profiles.parent().ok_or("配置路径无效")?;
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let _lock = ProfileLock::acquire(dir)?;
        let previous = Self::read_file(profiles)?;
        let mut next = previous.clone();
        // A damaged RDP file must not block operations on Incus machines.
        let items = profiles::read::<Profile>(profiles);
        let vnc = profiles::read::<vnc::Profile>(&profiles.with_file_name("vnc.json"));
        if let Ok(saved) = &vnc {
            next.retain_vnc(saved);
        }
        if let Ok(items) = &items {
            next.retain_profiles(items);
        }
        match change {
            Change::Favorite(key, true) => {
                if let Key::Rdp(id) = &key
                    && !items?.iter().any(|p| p.id == *id)
                {
                    return Err("该配置已被移除，请重新打开应用".into());
                }
                if let Key::Vnc { vnc: id } = &key
                    && !vnc?.iter().any(|p| p.id == *id)
                {
                    return Err("该配置已被移除，请重新打开应用".into());
                }
                next.favorites.insert(key);
            }
            Change::Favorite(key, false) => {
                next.favorites.remove(&key);
            }
            Change::Connected(profile) => {
                if items?.iter().any(|p| p.same_target(&profile)) {
                    next.visit(Key::Rdp(profile.id));
                }
            }
            Change::VncConnected(profile) => {
                if vnc?.iter().any(|p| p.same_target(&profile)) {
                    next.visit(Key::Vnc { vnc: profile.id });
                }
            }
            Change::Console(key) => next.visit(key),
            Change::ClearRecent(source) => next.recent.retain(|k| !source.includes(k)),
            Change::Forget(key) => next.recent.retain(|k| *k != key),
            Change::RenameRemote { old, endpoint, new } => next.remap(|mut key| {
                if let Key::Incus {
                    remote,
                    endpoint: address,
                    ..
                } = &mut key
                    && remote == &old
                    && *address == endpoint
                {
                    *remote = new.clone()?;
                }
                Some(key)
            }),
            Change::RenameVm(old, new) => next.remap(|mut key| {
                if key == old
                    && let Key::Incus { name, .. } = &mut key
                {
                    *name = new.clone();
                }
                Some(key)
            }),
        }
        if previous != next {
            let file = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
            serde_json::to_writer_pretty(&file, &next).map_err(|e| e.to_string())?;
            file.as_file().sync_all().map_err(|e| e.to_string())?;
            file.persist(dir.join("navigation.json"))
                .map_err(|e| e.error.to_string())?;
        }
        Ok(next)
    }
}

impl Navigation {
    pub fn visible(&self, key: Option<&Key>) -> bool {
        match self.view {
            View::Browse => true,
            View::Favorites => key.is_some_and(|k| self.activity.favorites.contains(k)),
            View::Recent => key.is_some_and(|k| self.activity.recent.contains(k)),
        }
    }
}

impl Workspace {
    pub(crate) fn vm_key(&self, remote: &str, vm: &VmId) -> Option<Key> {
        Some(Key::Incus {
            remote: remote.to_owned(),
            endpoint: self.endpoint(remote)?,
            project: vm.project.to_string(),
            name: vm.name.to_string(),
        })
    }

    pub(crate) fn nav_key(&self, id: &Resource) -> Option<Key> {
        match id {
            Resource::Incus { remote, vm } => self.vm_key(remote, vm),
            Resource::Rdp(p) => Some(Key::Rdp(p.id)),
            Resource::Vnc(p) => Some(Key::Vnc { vnc: p.id }),
        }
    }

    // RDP and VNC have separate identity spaces even if a UUID is reused.
    pub(crate) fn profile_changed(
        &mut self,
        key: Key,
        group: &str,
        added: bool,
        forget: bool,
        cx: &mut Context<Self>,
    ) {
        let source = match &key {
            Key::Rdp(_) => Source::Rdp,
            Key::Vnc { .. } => Source::Vnc,
            Key::Incus { .. } => return,
        };
        self.nav.activity.retain_profiles(&self.rdp.items);
        self.nav.activity.retain_vnc(&self.vnc.items);
        if added {
            if self.nav.source != Source::All {
                self.nav.source = source;
            }
            self.nav.view = View::Browse;
            self.filter.clear();
            self.nav.collapsed.remove(&(source, group.to_owned()));
            self.regroup();
        }
        if forget {
            self.nav.activity.recent.retain(|k| *k != key);
            self.record_activity(Change::Forget(key), cx);
        }
    }

    // SPICE and VNC share the frame receiver. Only the first frame from
    // the exact saved endpoint qualifies for recent connections.
    pub(crate) fn record_console_frame(&mut self, id: Resource, cx: &mut Context<Self>) {
        let change = match id {
            Resource::Vnc(p) if self.vnc.items.iter().any(|saved| saved.same_target(&p)) => {
                Change::VncConnected(p)
            }
            Resource::Incus { remote, vm } => {
                let Some(key) = self.vm_key(&remote, &vm) else {
                    return;
                };
                Change::Console(key)
            }
            _ => return,
        };
        self.record_activity(change, cx);
    }

    pub(crate) fn load_navigation(&mut self) {
        self.nav.config = profiles::config_path("rdp.json");
        if let Some(path) = self.nav.config.as_deref() {
            match Activity::load(path, &self.rdp.items) {
                Ok(mut activity) => {
                    activity.retain_vnc(&self.vnc.items);
                    self.nav.activity = activity;
                }
                Err(e) => self.report_error(e),
            }
        }
    }

    pub(crate) fn record_activity(&mut self, change: Change, cx: &mut Context<Self>) {
        let Some(path) = self
            .nav
            .config
            .clone()
            .or_else(|| self.rdp.profiles_path().map(ToOwned::to_owned))
            .or_else(|| {
                self.vnc
                    .profiles_path()
                    .map(|p| p.with_file_name("rdp.json"))
            })
        else {
            self.report_error("找不到配置目录，无法保存收藏和最近记录");
            cx.notify();
            return;
        };
        let previous = self.nav.write.take();
        self.nav.write = Some(cx.spawn(async move |this, cx| {
            if let Some(previous) = previous {
                previous.await;
            }
            let result = cx
                .background_executor()
                .spawn(async move { Activity::update(&path, change) })
                .await;
            this.update(cx, |s, cx| {
                match result {
                    Ok(mut activity) => {
                        activity.retain_profiles(&s.rdp.items);
                        activity.retain_vnc(&s.vnc.items);
                        s.nav.activity = activity;
                        s.regroup();
                    }
                    Err(e) => s.report_error(format!("收藏与最近记录未更新 · {e}")),
                }
                cx.notify();
            })
            .ok();
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rdp::RdpProvider;

    #[test]
    fn activity_merges_by_id_preserves_renames_and_limits_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rdp.json");
        let mut db = RdpProvider::open(Some(path.clone()));
        let profiles: Vec<_> = (0..12)
            .map(|i| {
                let p = Profile::new(
                    None,
                    "private-host",
                    &format!("private-user-{i}"),
                    "same-title",
                    "",
                )
                .unwrap();
                db.update(p.clone(), false).unwrap();
                Arc::new(p)
            })
            .collect();
        let before = fs::read(&path).unwrap();
        let stale = RdpProvider::open(Some(path.clone()));
        let a = &profiles[0];
        let b = &profiles[1];
        Activity::update(&path, Change::Favorite(Key::Rdp(a.id), true)).unwrap();
        let merged = Activity::update(
            stale.profiles_path().unwrap(),
            Change::Favorite(Key::Rdp(b.id), true),
        )
        .unwrap();
        assert_eq!(merged.favorites.len(), 2);
        for profile in &profiles {
            Activity::update(&path, Change::Connected(profile.clone())).unwrap();
        }
        let activity = Activity::update(&path, Change::Connected(profiles[4].clone())).unwrap();
        assert_eq!(activity.recent.len(), 10);
        assert_eq!(activity.recent[0], Key::Rdp(profiles[4].id));
        assert_eq!(activity.recent[1], Key::Rdp(profiles[11].id));
        assert!(!activity.recent.contains(&Key::Rdp(a.id)));
        assert_eq!(fs::read(&path).unwrap(), before);
        let data = fs::read_to_string(dir.path().join("navigation.json")).unwrap();
        assert!(!data.contains("private") && !data.contains("same-title"));
        let mut renamed = (**a).clone();
        renamed.name = "new-title".into();
        db.update(renamed.clone(), false).unwrap();
        let seen = Activity::update(&path, Change::Connected(a.clone())).unwrap();
        assert_eq!(seen.recent[0], Key::Rdp(a.id));
        assert!(seen.favorites.contains(&Key::Rdp(a.id)));
        db.update(renamed, true).unwrap();
        let late = Activity::update(&path, Change::Connected(a.clone())).unwrap();
        assert!(
            !late.recent.contains(&Key::Rdp(a.id)) && !late.favorites.contains(&Key::Rdp(a.id))
        );
        assert!(Activity::update(&path, Change::Favorite(Key::Rdp(a.id), true)).is_err());
        let fresh = Activity::load(&path, &db.items).unwrap();
        assert!(fresh.favorites.contains(&Key::Rdp(b.id)));
        assert_eq!(fresh.recent, late.recent);
    }

    #[test]
    fn simultaneous_history_and_favorite_writes_preserve_both_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rdp.json");
        let mut db = RdpProvider::open(Some(path.clone()));
        let profile = Profile::new(None, "pc", "user", "", "").unwrap();
        db.update(profile.clone(), false).unwrap();
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|threads| {
            threads.spawn(|| {
                start.wait();
                Activity::update(&path, Change::Favorite(Key::Rdp(profile.id), true)).unwrap();
            });
            start.wait();
            Activity::update(&path, Change::Connected(Arc::new(profile.clone()))).unwrap();
        });
        let stored = Activity::load(&path, &db.items).unwrap();
        assert_eq!(stored.recent, vec![Key::Rdp(profile.id)]);
        assert!(stored.favorites.contains(&Key::Rdp(profile.id)));
    }

    #[test]
    fn stale_session_cannot_mark_a_new_target_or_overwrite_damaged_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rdp.json");
        let mut db = RdpProvider::open(Some(path.clone()));
        let p = Profile::new(None, "host", "alice", "desk", "").unwrap();
        db.update(p.clone(), false).unwrap();
        let mut other = p.clone();
        other.username = "bob".into();
        db.update(other, false).unwrap();
        let next = Activity::update(&path, Change::Connected(Arc::new(p.clone()))).unwrap();
        assert!(next.recent.is_empty());
        let activity = dir.path().join("navigation.json");
        fs::write(&activity, "invalid").unwrap();
        let fresh = RdpProvider::open(Some(path.clone()));
        assert!(Activity::load(&path, &fresh.items).is_err());
        assert_eq!(fresh.items.len(), 1);
        assert!(Activity::update(&path, Change::Favorite(Key::Rdp(p.id), true)).is_err());
        assert_eq!(fs::read_to_string(activity).unwrap(), "invalid");
    }

    #[test]
    fn legacy_history_imports_once_and_does_not_mutate_the_legacy_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rdp.json");
        let mut db = RdpProvider::open(Some(path.clone()));
        let profile = Profile::new(None, "desk", "demo", "", "").unwrap();
        db.update(profile.clone(), false).unwrap();
        let legacy = dir.path().join("rdp-activity.json");
        let data = serde_json::json!({"favorites":[profile.id],"recent":[profile.id,profile.id]})
            .to_string();
        fs::write(&legacy, &data).unwrap();
        let initial = Activity::load(&path, &db.items).unwrap();
        assert!(initial.favorites.contains(&Key::Rdp(profile.id)));
        assert_eq!(initial.recent, vec![Key::Rdp(profile.id)]);
        assert!(!dir.path().join("navigation.json").exists());
        Activity::update(&path, Change::ClearRecent(Source::All)).unwrap();
        assert_eq!(fs::read_to_string(&legacy).unwrap(), data);
        let next = Activity::load(&path, &db.items).unwrap();
        assert_eq!(initial.favorites, next.favorites);
        assert!(next.recent.is_empty());
    }

    #[test]
    fn incus_identity_scopes_rename_and_removal_and_survives_broken_rdp_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/rdp.json");
        let vm = |remote: &str, host, project: &str, name: &str| Key::Incus {
            remote: remote.into(),
            endpoint: [host; 32],
            project: project.into(),
            name: name.into(),
        };
        let a = vm("lab", 1, "test", "demo");
        let b = vm("lab", 2, "test", "demo");
        let c = vm("other", 1, "test", "demo");
        let d = vm("lab", 1, "work", "demo");
        for key in [&a, &b, &c, &d] {
            Activity::update(&path, Change::Favorite(key.clone(), true)).unwrap();
            Activity::update(&path, Change::Console(key.clone())).unwrap();
        }
        fs::write(&path, "damaged").unwrap();
        let renamed = Activity::update(&path, Change::RenameVm(a, "dev".into())).unwrap();
        assert!(renamed.favorites.contains(&vm("lab", 1, "test", "dev")));
        assert!(renamed.favorites.contains(&d));
        let moved = Activity::update(
            &path,
            Change::RenameRemote {
                old: "lab".into(),
                endpoint: [1; 32],
                new: Some("office".into()),
            },
        )
        .unwrap();
        assert_eq!(
            moved.recent,
            vec![
                vm("office", 1, "work", "demo"),
                c.clone(),
                b.clone(),
                vm("office", 1, "test", "dev")
            ]
        );
        let removed = Activity::update(
            &path,
            Change::RenameRemote {
                old: "office".into(),
                endpoint: [1; 32],
                new: None,
            },
        )
        .unwrap();
        assert_eq!(removed.recent, vec![c.clone(), b.clone()]);
        assert_eq!(removed.favorites, BTreeSet::from([b, c]));
        assert_eq!(fs::read_to_string(path).unwrap(), "damaged");
    }
}
