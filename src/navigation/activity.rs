//! Disk-backed favorites and visit scores. All changes are merged under
//! the profile lock, independent of the window and its visible filters.
use super::{Key, Source};
use crate::{
    profiles::{self, ProfileLock},
    rdp::Profile,
    vnc,
};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashSet},
    fs,
    path::Path,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

const RECENT_LIMIT: usize = 10;
const USAGE_LIMIT: usize = 256;
const VISIT: u64 = 1_000_000;
const HALF_LIFE: u64 = 14 * 24 * 60 * 60;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Usage {
    key: Key,
    points: u64,
    updated: u64,
}

impl Usage {
    fn score(&self, at: u64) -> u64 {
        let age = at.saturating_sub(self.updated);
        (self.points as f64 * 2f64.powf(-(age as f64) / HALF_LIFE as f64)).round() as u64
    }
}

#[derive(Default)]
pub(super) struct Ranking(BTreeMap<Key, (u64, usize)>);

impl Ranking {
    fn new(activity: &Activity, at: u64) -> Self {
        let mut ranks = BTreeMap::new();
        for usage in &activity.usage {
            ranks.insert(usage.key.clone(), (usage.score(at), usize::MAX));
        }
        for (index, key) in activity.recent.iter().enumerate() {
            ranks.entry(key.clone()).or_default().1 = index;
        }
        Self(ranks)
    }

    pub(super) fn order(
        &self,
        key: Option<&Key>,
        activity: &Activity,
    ) -> (bool, Reverse<u64>, usize) {
        let pinned = key.is_some_and(|k| activity.favorites.contains(k));
        let (score, recent) = key
            .and_then(|k| self.0.get(k))
            .copied()
            .unwrap_or((0, usize::MAX));
        (!pinned, Reverse(score), recent)
    }
}

#[derive(Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Activity {
    pub favorites: BTreeSet<Key>,
    pub recent: Vec<Key>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    usage: Vec<Usage>,
}

pub(crate) enum Change {
    Favorite(Key, bool),
    Connected(Arc<Profile>),
    Console(Key),
    ClearHistory(Source),
    VncConnected(Arc<vnc::Profile>),
    Forget(Key),
    RenameRemote {
        old: String,
        endpoint: [u8; 32],
        new: Option<String>,
    },
    RenameVm(Key, String),
}

impl Change {
    pub(super) fn is_visit(&self) -> bool {
        matches!(
            self,
            Self::Connected(_) | Self::VncConnected(_) | Self::Console(_)
        )
    }
}

impl Activity {
    pub(super) fn ranking(&self) -> Ranking {
        Ranking::new(self, now())
    }

    pub(super) fn forget(&mut self, key: &Key) {
        self.retain_history(|k| k != key);
    }

    fn read_file(profiles: &Path) -> Result<Self, String> {
        for name in ["navigation.json", "rdp-activity.json"] {
            match fs::read(profiles.with_file_name(name)) {
                Ok(data) => {
                    let mut activity: Self = serde_json::from_slice(&data)
                        .map_err(|_| format!("{name} 格式无效，已保留原文件"))?;
                    activity.normalize();
                    return Ok(activity);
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
        self.retain_history(valid);
    }

    pub(super) fn retain_vnc(&mut self, items: &[vnc::Profile]) {
        let ids: HashSet<_> = items.iter().map(|p| p.id).collect();
        let valid = |k: &Key| !matches!(k, Key::Vnc { vnc } if !ids.contains(vnc));
        self.favorites.retain(valid);
        self.retain_history(valid);
    }

    fn normalize(&mut self) {
        let mut seen = BTreeSet::new();
        self.recent.retain(|k| seen.insert(k.clone()));
        self.recent.truncate(RECENT_LIMIT);
        seen.clear();
        self.usage.retain(|u| seen.insert(u.key.clone()));
        self.usage.truncate(USAGE_LIMIT);
    }

    fn retain_history(&mut self, keep: impl Fn(&Key) -> bool) {
        self.recent.retain(&keep);
        self.usage.retain(|u| keep(&u.key));
    }

    fn visit_at(&mut self, key: Key, at: u64) {
        let previous = self
            .usage
            .iter()
            .find(|u| u.key == key)
            .map_or(0, |u| u.score(at));
        self.forget(&key);
        self.usage.insert(
            0,
            Usage {
                key: key.clone(),
                points: previous.saturating_add(VISIT),
                updated: at,
            },
        );
        self.usage.truncate(USAGE_LIMIT);
        self.recent.insert(0, key);
        self.recent.truncate(RECENT_LIMIT);
    }

    pub fn has_history(&self, source: Source) -> bool {
        self.recent.iter().any(|k| source.includes(k))
            || self.usage.iter().any(|u| source.includes(&u.key))
    }

    fn remap(&mut self, f: impl Fn(Key) -> Option<Key>) {
        self.favorites = std::mem::take(&mut self.favorites)
            .into_iter()
            .filter_map(&f)
            .collect();
        self.recent = std::mem::take(&mut self.recent)
            .into_iter()
            .filter_map(&f)
            .collect();
        self.usage = std::mem::take(&mut self.usage)
            .into_iter()
            .filter_map(|u| {
                Some(Usage {
                    key: f(u.key)?,
                    ..u
                })
            })
            .collect();
        self.normalize();
    }

    // Serialize with profile edits. Merge into the latest file under the lock
    // so two windows can favorite different machines without losing either.
    pub(super) fn update(profiles: &Path, change: Change) -> Result<Self, String> {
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
                    next.visit_at(Key::Rdp(profile.id), now());
                }
            }
            Change::VncConnected(profile) => {
                if vnc?.iter().any(|p| p.same_target(&profile)) {
                    next.visit_at(Key::Vnc { vnc: profile.id }, now());
                }
            }
            Change::Console(key) => next.visit_at(key, now()),
            Change::ClearHistory(source) => next.retain_history(|k| !source.includes(k)),
            Change::Forget(key) => next.forget(&key),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rdp::RdpProvider;
    use uuid::Uuid;

    #[test]
    fn visit_scores_decay_and_recency_breaks_ties_without_unpinning() {
        let mut activity = Activity::default();
        let a = Key::Rdp(Uuid::from_u128(1));
        let b = Key::Vnc {
            vnc: Uuid::from_u128(1),
        };
        let order = |activity: &Activity, at| {
            let ranking = Ranking::new(activity, at);
            ranking
                .order(Some(&a), activity)
                .cmp(&ranking.order(Some(&b), activity))
        };
        activity.visit_at(a.clone(), 10);
        activity.visit_at(a.clone(), 10);
        activity.visit_at(b.clone(), 11);
        assert!(order(&activity, 11).is_lt());
        assert_eq!(activity.usage[1].score(0), 2 * VISIT);
        assert_eq!(activity.usage[1].score(10 + HALF_LIFE), VISIT);
        activity.visit_at(b.clone(), 10 + HALF_LIFE * 2);
        assert!(order(&activity, 10 + HALF_LIFE * 2).is_gt());
        activity.favorites.insert(a.clone());
        assert!(order(&activity, 10 + HALF_LIFE * 2).is_lt());

        let mut ties = Activity::default();
        ties.visit_at(a.clone(), 5);
        ties.visit_at(b.clone(), 5);
        assert!(order(&ties, 5).is_gt());
        ties.visit_at(a.clone(), 5);
        ties.visit_at(b.clone(), 5);
        assert!(order(&ties, 5).is_gt());
    }

    #[test]
    fn usage_is_bounded_and_forgotten_independently_of_recent_list() {
        let mut activity = Activity::default();
        for i in 0..=USAGE_LIMIT {
            activity.visit_at(Key::Rdp(Uuid::from_u128(i as u128)), i as u64);
        }
        assert_eq!(activity.usage.len(), USAGE_LIMIT);
        assert!(
            !activity
                .usage
                .iter()
                .any(|u| u.key == Key::Rdp(Uuid::nil()))
        );
        for i in 0..RECENT_LIMIT {
            activity.visit_at(
                Key::Vnc {
                    vnc: Uuid::from_u128(i as u128),
                },
                500,
            );
        }
        assert!(activity.recent.iter().all(|k| Source::Vnc.includes(k)));
        assert!(activity.has_history(Source::Rdp));
        activity.retain_profiles(&[]);
        assert!(!activity.has_history(Source::Rdp));
        assert!(activity.has_history(Source::Vnc));
    }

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
        assert_eq!(activity.usage.len(), 12);
        assert_eq!(activity.usage[0].key, Key::Rdp(profiles[4].id));
        assert!(activity.usage[0].points > VISIT);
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
        Activity::update(&path, Change::ClearHistory(Source::All)).unwrap();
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
        assert_eq!(
            removed
                .usage
                .iter()
                .map(|u| u.key.clone())
                .collect::<Vec<_>>(),
            removed.recent
        );
        assert_eq!(removed.favorites, BTreeSet::from([b, c]));
        assert_eq!(fs::read_to_string(path).unwrap(), "damaged");
    }
}
