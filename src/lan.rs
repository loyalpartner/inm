//! Explicit, one-shot local sharing. Only these wire fields can leave the
//! machine. IDs, Keychain references and Incus trust stay local.
mod transport;
pub(crate) use transport::{Event, Job, Mode};

use crate::{
    incus_remote::Entry,
    profiles::{self, SavedProfile},
    rdp,
    remote_command::{Action, Change},
    vnc,
};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, fs, path::Path};

pub(crate) const PENDING: &str = "incus-pending.json";
const MAX_ITEMS: usize = 512;
const MAX_BYTES: usize = 1024 * 1024;

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Incus {
    pub name: String,
    pub address: String,
}

impl Incus {
    pub fn register(&self) -> Change {
        Change {
            action: Action::Add,
            name: self.name.clone(),
            value: self.address.clone(),
        }
    }
    fn validate(&self) -> Result<(), String> {
        if self.name.len() > 255
            || self.address.len() > 512
            || !self.address.starts_with("https://")
        {
            return Err("只能同步 HTTPS 类型的 Incus 远端".into());
        }
        self.register().validate(&[], "")
    }
    fn exists(&self, entries: &[Entry]) -> bool {
        entries
            .iter()
            .any(|e| e.name == self.name || same_url(&e.address, &self.address))
    }
}

fn same_url(a: &str, b: &str) -> bool {
    a.trim_end_matches('/')
        .eq_ignore_ascii_case(b.trim_end_matches('/'))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Windows {
    name: String,
    group: String,
    address: String,
    username: String,
    audio: bool,
    dual_monitor: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Desktop {
    name: String,
    group: String,
    address: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Share {
    version: u8,
    rdp: Vec<Windows>,
    vnc: Vec<Desktop>,
    incus: Vec<Incus>,
}

impl Share {
    pub fn local(rdp: &[rdp::Profile], vnc: &[vnc::Profile], entries: &[Entry]) -> Self {
        Self {
            version: 1,
            rdp: rdp
                .iter()
                .map(|p| Windows {
                    name: p.name.clone(),
                    group: p.group.clone(),
                    address: p.address.clone(),
                    username: p.username.clone(),
                    audio: p.audio,
                    dual_monitor: p.dual_monitor,
                })
                .collect(),
            vnc: vnc
                .iter()
                .map(|p| Desktop {
                    name: p.name.clone(),
                    group: p.group.clone(),
                    address: p.address.clone(),
                })
                .collect(),
            incus: entries
                .iter()
                .map(|p| Incus {
                    name: p.name.clone(),
                    address: p.address.clone(),
                })
                .filter(|p| p.validate().is_ok())
                .collect(),
        }
    }
    pub fn summary(&self) -> String {
        format!(
            "RDP {} · VNC {} · Incus {}",
            self.rdp.len(),
            self.vnc.len(),
            self.incus.len()
        )
    }
    fn check(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err("配置版本不兼容，请升级 inm".into());
        }
        match self.rdp.len() + self.vnc.len() + self.incus.len() {
            0 => Err("没有可分享的配置".into()),
            n if n > MAX_ITEMS => Err("单次分享最多 512 条配置".into()),
            _ => Ok(()),
        }
    }
    pub fn plan(
        self,
        rdp: &[rdp::Profile],
        vnc: &[vnc::Profile],
        entries: &[Entry],
        pending: Vec<Incus>,
    ) -> Result<Plan, String> {
        self.check()?;
        let mut plan = Plan {
            pending,
            ..Default::default()
        };
        let mut windows = Index::default();
        for p in rdp {
            windows.record(
                &p.name,
                &p.group,
                &p.username,
                &profiles::Target::normalize(&p.address, 3389)?,
            );
        }
        for item in self.rdp {
            let mut new =
                rdp::Profile::new(None, &item.address, &item.username, &item.name, &item.group)?;
            new.audio = item.audio;
            new.dual_monitor = item.dual_monitor;
            if !windows.insert(&new.name, &new.group, &new.username, &new.address) {
                plan.skipped += 1;
            } else {
                plan.rdp.push(new)
            }
        }
        let mut desktops = Index::default();
        for p in vnc {
            desktops.record(
                &p.name,
                &p.group,
                "",
                &profiles::Target::normalize(&p.address, 5900)?,
            );
        }
        for item in self.vnc {
            let new = vnc::Profile::new(None, &item.address, &item.name, &item.group)?;
            if !desktops.insert(&new.name, &new.group, "", &new.address) {
                plan.skipped += 1;
            } else {
                plan.vnc.push(new)
            }
        }
        for item in self.incus {
            item.validate()?;
            if item.exists(entries)
                || plan
                    .pending
                    .iter()
                    .chain(&plan.incus)
                    .any(|p| p.name == item.name || same_url(&p.address, &item.address))
            {
                plan.skipped += 1;
            } else {
                plan.incus.push(item)
            }
        }
        Ok(plan)
    }
}

/// Index every address, including aliases of a pre-existing profile.
/// A rejected row must not reserve any of its otherwise unused addresses.
#[derive(Default)]
struct Index {
    labels: HashSet<(String, String)>,
    endpoints: HashSet<(String, String)>,
}
impl Index {
    fn record(&mut self, name: &str, group: &str, user: &str, address: &str) {
        if !name.is_empty() {
            self.labels
                .insert((group.to_lowercase(), name.to_lowercase()));
        }
        self.endpoints.extend(
            address
                .split(", ")
                .map(|ip| (user.to_lowercase(), ip.to_owned())),
        );
    }

    fn insert(&mut self, name: &str, group: &str, user: &str, address: &str) -> bool {
        if self
            .labels
            .contains(&(group.to_lowercase(), name.to_lowercase()))
            || address.split(", ").any(|ip| {
                self.endpoints
                    .contains(&(user.to_lowercase(), ip.to_owned()))
            })
        {
            return false;
        }
        self.record(name, group, user, address);
        true
    }
}

pub(crate) fn pending(dir: &Path) -> Result<Vec<Incus>, String> {
    let data = match fs::read(dir.join(PENDING)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        result => result.map_err(|e| e.to_string())?,
    };
    let items: Vec<Incus> = serde_json::from_slice(&data).map_err(|_| "待授权配置已损坏")?;
    for p in &items {
        p.validate()?;
    }
    Ok(items)
}

pub(crate) fn remove_pending(dir: &Path, item: &Incus) -> Result<(), String> {
    let _lock = profiles::ProfileLock::acquire(dir)?;
    let mut items = pending(dir)?;
    items.retain(|p| p != item);
    profiles::stage(dir, &items)?
        .persist(dir.join(PENDING))
        .map_err(|e| e.error.to_string())?;
    Ok(())
}

#[derive(Default)]
pub(crate) struct Plan {
    pub rdp: Vec<rdp::Profile>,
    pub vnc: Vec<vnc::Profile>,
    pub incus: Vec<Incus>,
    pub skipped: usize,
    pending: Vec<Incus>,
}

impl Plan {
    pub fn count(&self) -> usize {
        self.rdp.len() + self.vnc.len() + self.incus.len()
    }

    // Stage everything before replacing a file. After an interrupted commit
    // each file is valid and reimporting skips every previously added entry.
    pub fn apply(
        &self,
        dir: &Path,
        rdp: &[rdp::Profile],
        vnc: &[vnc::Profile],
        entries: &[Entry],
    ) -> Result<(), String> {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let _lock = profiles::ProfileLock::acquire(dir)?;
        if profiles::read::<rdp::Profile>(&dir.join("rdp.json"))? != rdp
            || profiles::read::<vnc::Profile>(&dir.join("vnc.json"))? != vnc
            || pending(dir)? != self.pending
            || self.incus.iter().any(|p| p.exists(entries))
        {
            return Err("本机配置已变化，请重新预览".into());
        }
        let mut writes = Vec::new();
        if !self.rdp.is_empty() {
            writes.push(("rdp.json", stage(dir, rdp, &self.rdp)?));
        }
        if !self.vnc.is_empty() {
            writes.push(("vnc.json", stage(dir, vnc, &self.vnc)?));
        }
        if !self.incus.is_empty() {
            let mut next = self.pending.clone();
            next.extend_from_slice(&self.incus);
            writes.push((PENDING, profiles::stage(dir, &next)?));
        }
        for (file, staged) in writes {
            staged
                .persist(dir.join(file))
                .map_err(|_| format!("{file} 写入失败，部分配置可能已添加，请重新同步"))?;
        }
        Ok(())
    }
}

fn stage<P: SavedProfile>(
    dir: &Path,
    old: &[P],
    added: &[P],
) -> Result<tempfile::NamedTempFile, String> {
    let mut items = old.to_vec();
    items.extend_from_slice(added);
    items.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));
    profiles::stage(dir, &items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn remote(name: &str, address: &str) -> Entry {
        Entry {
            name: name.into(),
            address: address.into(),
            default: false,
        }
    }

    #[test]
    fn import_never_exports_or_reuses_identity_and_round_trips_multi_ip() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let mut pc = rdp::Profile::new(None, "test, [::1]:3390", "user", "北京", "work").unwrap();
        pc.credential = Some(Uuid::new_v4());
        pc.audio = true;
        let vnc = vnc::Profile::new(None, "pc,pc2", "Mac", "office").unwrap();
        let share = Share::local(
            std::slice::from_ref(&pc),
            std::slice::from_ref(&vnc),
            &[
                remote("lab", "https://incus.test:8443"),
                remote("local", "unix:///tmp/incus"),
                remote("unsafe", "https://user:token@incus.test:8443"),
            ],
        );
        let json = serde_json::to_string(&share).unwrap();
        for banned in [
            "credential",
            "unix:",
            "token",
            &pc.id.to_string(),
            &vnc.id.to_string(),
            &pc.credential.unwrap().to_string(),
        ] {
            assert!(!json.contains(banned));
        }
        let plan = share.plan(&[], &[], &[], vec![]).unwrap();
        assert_eq!(plan.count(), 3);
        plan.apply(dir, &[], &[], &[]).unwrap();
        let windows = profiles::read::<rdp::Profile>(&dir.join("rdp.json")).unwrap();
        let macs = profiles::read::<vnc::Profile>(&dir.join("vnc.json")).unwrap();
        assert_ne!(windows[0].id, pc.id);
        assert_ne!(macs[0].id, vnc.id);
        assert_eq!(windows[0].address, pc.address);
        assert!(windows[0].audio && windows[0].credential.is_none());
        let waiting = pending(dir).unwrap();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].register().value, "https://incus.test:8443");
        let again = serde_json::from_str::<Share>(&json)
            .unwrap()
            .plan(&windows, &macs, &[], waiting.clone())
            .unwrap();
        assert_eq!((again.count(), again.skipped), (0, 3));
        remove_pending(dir, &waiting[0]).unwrap();
        assert!(pending(dir).unwrap().is_empty());
        assert!(!dir.join("config.yml").exists());
    }

    #[test]
    fn preview_retains_local_conflicts_and_rejects_changed_files() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let mut local = rdp::Profile::new(None, "pc,alt", "lee", "mine", "dev").unwrap();
        local.credential = Some(Uuid::new_v4());
        let incoming = [
            rdp::Profile::new(None, "alt", "Lee", "different", "other").unwrap(),
            rdp::Profile::new(None, "other", "user", "mine", "dev").unwrap(),
            rdp::Profile::new(None, "pc", "admin", "admin", "dev").unwrap(),
        ];
        let share = Share::local(&incoming, &[], &[remote("host", "https://dev.test:8443")]);
        let original = profiles::update(&dir.join("rdp.json"), &[], local.clone(), false).unwrap();
        let plan = share
            .plan(
                &original,
                &[],
                &[remote("host", "https://different.test:8443")],
                vec![],
            )
            .unwrap();
        assert_eq!((plan.count(), plan.skipped), (1, 3));
        fs::write(dir.join("vnc.json"), b"invalid").unwrap();
        assert!(plan.apply(dir, &original, &[], &[]).is_err());
        assert_eq!(fs::read(dir.join("vnc.json")).unwrap(), b"invalid");
        let saved = profiles::read::<rdp::Profile>(&dir.join("rdp.json")).unwrap();
        assert!(saved == original);
        fs::write(dir.join("vnc.json"), b"[]").unwrap();
        plan.apply(dir, &original, &[], &[]).unwrap();
        assert!(
            profiles::read::<rdp::Profile>(&dir.join("rdp.json"))
                .unwrap()
                .contains(&local)
        );
    }

    #[test]
    fn invalid_payloads_never_reach_disk() {
        let s = Share::local(
            &[],
            &[vnc::Profile::new(None, "desk", "test", "").unwrap()],
            &[],
        );
        let mut value = serde_json::to_value(s).unwrap();
        value["vnc"][0]["password"] = "reject".into();
        assert!(serde_json::from_value::<Share>(value).is_err());
        let mut s = Share::local(&[], &[], &[remote("peer", "https://host:8443")]);
        s.incus[0].address = "A".repeat(64);
        assert!(s.plan(&[], &[], &[], vec![]).is_err());
    }
}
