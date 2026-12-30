//! Per-user navigation history. Keep the profile file readable by older clients.
//! Only stable profile IDs are persisted here, never a connection snapshot.
use super::{Profile, read};
use crate::profiles::ProfileLock;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashSet},
    fs,
    path::Path,
    sync::Arc,
};
use uuid::Uuid;

const LIMIT: usize = 10;

#[derive(Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Activity {
    pub favorites: BTreeSet<Uuid>,
    pub recent: Vec<Uuid>,
}

pub enum Change {
    Favorite(Uuid, bool),
    Connected(Arc<Profile>),
    ClearRecent,
    Forget(Uuid),
}

impl Activity {
    fn read_file(profiles: &Path) -> Result<Self, String> {
        match fs::read(profiles.with_file_name("rdp-activity.json")) {
            Ok(data) => serde_json::from_slice(&data)
                .map_err(|_| "RDP 收藏与最近记录格式无效，已保留原文件".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.to_string()),
        }
    }

    pub(super) fn load(path: &Path, items: &[Profile]) -> Result<Self, String> {
        let mut activity = Self::read_file(path)?;
        activity.retain_profiles(items);
        Ok(activity)
    }

    pub fn retain_profiles(&mut self, items: &[Profile]) {
        let mut ids: HashSet<_> = items.iter().map(|p| p.id).collect();
        self.favorites.retain(|id| ids.contains(id));
        self.recent.retain(|id| ids.remove(id));
        self.recent.truncate(LIMIT);
    }

    pub fn recent_index(&self, id: Uuid) -> Option<usize> {
        self.recent.iter().position(|&entry| entry == id)
    }

    // Apply one operation to the latest snapshot, not to a stale UI copy.
    pub fn update(profiles: &Path, change: Change) -> Result<Self, String> {
        let dir = profiles.parent().ok_or("配置路径无效")?;
        let _lock = ProfileLock::acquire(dir)?;
        let items = read(profiles)?;
        let previous = Self::read_file(profiles)?;
        let mut next = previous.clone();
        next.retain_profiles(&items);
        match change {
            Change::Favorite(id, true) => {
                if !items.iter().any(|p| p.id == id) {
                    return Err("该配置已被移除，请重新打开应用".into());
                }
                next.favorites.insert(id);
            }
            Change::Favorite(id, false) => {
                next.favorites.remove(&id);
            }
            Change::Connected(profile) => {
                if items.iter().any(|p| p.same_target(&profile)) {
                    next.recent.retain(|id| *id != profile.id);
                    next.recent.insert(0, profile.id);
                    next.recent.truncate(LIMIT);
                }
            }
            Change::ClearRecent => next.recent.clear(),
            Change::Forget(id) => next.recent.retain(|v| *v != id),
        }
        if previous != next {
            let file = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
            serde_json::to_writer_pretty(&file, &next).map_err(|e| e.to_string())?;
            file.as_file().sync_all().map_err(|e| e.to_string())?;
            file.persist(dir.join("rdp-activity.json"))
                .map_err(|e| e.error.to_string())?;
        }
        Ok(next)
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
        Activity::update(&path, Change::Favorite(a.id, true)).unwrap();
        let merged =
            Activity::update(stale.profiles_path().unwrap(), Change::Favorite(b.id, true)).unwrap();
        assert_eq!(merged.favorites.len(), 2);
        for profile in &profiles {
            Activity::update(&path, Change::Connected(profile.clone())).unwrap();
        }
        let activity = Activity::update(&path, Change::Connected(profiles[4].clone())).unwrap();
        assert_eq!(activity.recent.len(), 10);
        assert_eq!(activity.recent[0], profiles[4].id);
        assert_eq!(activity.recent[1], profiles[11].id);
        assert!(!activity.recent.contains(&a.id));
        assert_eq!(fs::read(&path).unwrap(), before);
        let data = fs::read_to_string(dir.path().join("rdp-activity.json")).unwrap();
        assert!(!data.contains("private") && !data.contains("same-title"));
        let mut renamed = (**a).clone();
        renamed.name = "new-title".into();
        db.update(renamed.clone(), false).unwrap();
        let seen = Activity::update(&path, Change::Connected(a.clone())).unwrap();
        assert_eq!(seen.recent[0], a.id);
        assert!(seen.favorites.contains(&a.id));
        db.update(renamed, true).unwrap();
        let late = Activity::update(&path, Change::Connected(a.clone())).unwrap();
        assert!(!late.recent.contains(&a.id) && !late.favorites.contains(&a.id));
        assert!(Activity::update(&path, Change::Favorite(a.id, true)).is_err());
        let fresh = RdpProvider::open(Some(path));
        assert!(fresh.activity.favorites.contains(&b.id));
        assert_eq!(fresh.activity.recent, late.recent);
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
                Activity::update(&path, Change::Favorite(profile.id, true)).unwrap();
            });
            start.wait();
            Activity::update(&path, Change::Connected(Arc::new(profile.clone()))).unwrap();
        });
        let stored = RdpProvider::open(Some(path));
        assert_eq!(stored.activity.recent, vec![profile.id]);
        assert!(stored.activity.favorites.contains(&profile.id));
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
        let activity = dir.path().join("rdp-activity.json");
        fs::write(&activity, "invalid").unwrap();
        let fresh = RdpProvider::open(Some(path.clone()));
        assert!(fresh.error.is_some());
        assert_eq!(fresh.items.len(), 1);
        assert!(Activity::update(&path, Change::Favorite(p.id, true)).is_err());
        assert_eq!(fs::read_to_string(activity).unwrap(), "invalid");
    }
}
