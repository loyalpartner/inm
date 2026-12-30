//! Saved VNC targets. Only the connection form and handshake own a password.
use crate::profiles::{self, Target};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub id: Uuid,
    pub address: String,
    pub name: String,
    pub group: String,
}

impl Profile {
    pub fn new(id: Option<Uuid>, address: &str, name: &str, group: &str) -> Result<Self, String> {
        if [name, group]
            .iter()
            .any(|s| s.len() > 512 || s.chars().any(char::is_control))
        {
            return Err("名称或分组过长，或包含控制字符".into());
        }
        Ok(Self {
            id: id.unwrap_or_else(Uuid::new_v4),
            address: Target::parse(address, 5900)?.endpoint(),
            name: name.trim().into(),
            group: group.trim().into(),
        })
    }

    pub fn same_target(&self, other: &Self) -> bool {
        self.id == other.id && self.address == other.address
    }

    pub fn title(&self) -> &str {
        if self.name.is_empty() {
            &self.address
        } else {
            &self.name
        }
    }

    pub fn matches(&self, query: &crate::navigation::Query) -> bool {
        ["vnc", &self.name, &self.address, &self.group]
            .iter()
            .any(|s| query.matches(s))
    }
}

impl profiles::SavedProfile for Profile {
    const PROTOCOL: &'static str = "VNC";
    fn id(&self) -> Uuid {
        self.id
    }
    fn sort_key(&self) -> (&str, &str) {
        (&self.group, self.title())
    }
    fn validate(&self) -> Result<(), String> {
        Self::new(Some(self.id), &self.address, &self.name, &self.group).map(|_| ())
    }
}

#[derive(Default, Clone)]
pub struct VncProvider {
    pub items: Vec<Profile>,
    pub error: Option<String>,
    path: Option<PathBuf>,
}
impl VncProvider {
    pub fn profiles_path(&self) -> Option<&std::path::Path> {
        self.path.as_deref()
    }
    pub fn open(path: Option<PathBuf>) -> Self {
        match path
            .as_deref()
            .ok_or_else(|| "找不到用户配置目录".to_owned())
            .and_then(profiles::read)
        {
            Ok(items) => Self {
                items,
                path,
                error: None,
            },
            Err(error) => Self {
                error: Some(error),
                ..Default::default()
            },
        }
    }

    pub fn update(&mut self, profile: Profile, remove: bool) -> Result<(), String> {
        let path = self.path.as_deref().ok_or("VNC 配置不可用，仍可直接连接")?;
        self.items = profiles::update(path, &self.items, profile, remove)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_preserve_identity_and_reject_stale_or_corrupt_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vnc.json");
        let mut provider = VncProvider::open(Some(path.clone()));
        let p = Profile::new(None, "[::1]:5901", "one", "test").unwrap();
        assert_eq!(p.address, "[::1]:5901");
        assert!(Profile::new(None, "host:0", "", "").is_err());
        provider.update(p.clone(), false).unwrap();
        let mut stale = provider.clone();
        let edited = Profile::new(Some(p.id), "NEW.example", "two", "dev").unwrap();
        provider.update(edited, false).unwrap();
        assert_eq!(provider.items.len(), 1);
        assert_eq!(provider.items[0].id, p.id);
        assert_eq!(provider.items[0].address, "new.example:5900");
        assert!(stale.update(p.clone(), true).is_err());
        std::fs::write(&path, b"invalid").unwrap();
        let mut broken = VncProvider::open(Some(path.clone()));
        assert!(broken.error.is_some());
        assert!(broken.update(p, false).is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"invalid");
    }
}
