//! Direct Windows Remote Desktop targets are independent of Incus remotes.
mod activity;
use crate::profiles::{self, Target};
pub use activity::{Activity, Change};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// The only data that can reach the profile file. Credentials live in the
/// sign-in dialog and the transport, never in a profile or a tab snapshot.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<Uuid>,
    pub address: String,
    pub username: String,
    pub name: String,
    pub group: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub audio: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dual_monitor: bool,
}

impl Profile {
    pub fn new(
        id: Option<Uuid>,
        address: &str,
        username: &str,
        name: &str,
        group: &str,
    ) -> Result<Self, String> {
        let address = Target::parse(address, 3389)?.endpoint();
        let username = username.trim();
        if username.is_empty()
            || username.split('\\').count() > 2
            || username.split('\\').any(str::is_empty)
        {
            return Err("请输入用户名或 域\\用户名".into());
        }
        if [username, name, group]
            .iter()
            .any(|s| s.len() > 512 || s.chars().any(char::is_control))
        {
            return Err("账户、名称或分组过长，或包含控制字符".into());
        }
        Ok(Self {
            id: id.unwrap_or_else(Uuid::new_v4),
            credential: None,
            address,
            username: username.into(),
            name: name.trim().into(),
            group: group.trim().into(),
            audio: false,
            dual_monitor: false,
        })
    }

    pub fn same_target(&self, other: &Profile) -> bool {
        self.id == other.id && self.address == other.address && self.username == other.username
    }

    pub fn title(&self) -> &str {
        if self.name.is_empty() {
            &self.address
        } else {
            &self.name
        }
    }
    pub fn matches(&self, needle: &str) -> bool {
        [
            "rdp",
            &self.name,
            &self.address,
            &self.group,
            &self.username,
        ]
        .iter()
        .any(|s| s.to_lowercase().contains(needle))
    }
}

#[derive(Clone, Default)]
pub struct RdpProvider {
    pub items: Vec<Profile>,
    pub activity: Activity,
    pub collapsed: std::collections::HashSet<String>,
    pub error: Option<String>,
    path: Option<PathBuf>,
}

impl profiles::SavedProfile for Profile {
    const PROTOCOL: &'static str = "RDP";
    fn id(&self) -> Uuid {
        self.id
    }
    fn sort_key(&self) -> (&str, &str) {
        (&self.group, self.title())
    }
    fn validate(&self) -> Result<(), String> {
        Self::new(
            Some(self.id),
            &self.address,
            &self.username,
            &self.name,
            &self.group,
        )
        .map(|_| ())
    }
}

fn read(path: &Path) -> Result<Vec<Profile>, String> {
    profiles::read(path)
}

impl RdpProvider {
    pub fn profiles_path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn load() -> Self {
        Self::open(profiles::config_path("rdp.json"))
    }
    pub(crate) fn open(path: Option<PathBuf>) -> Self {
        let Some(path) = path else {
            return Self {
                error: Some("找不到用户配置目录".into()),
                ..Default::default()
            };
        };
        let items = match read(&path) {
            Ok(items) => items,
            Err(error) => {
                return Self {
                    error: Some(error),
                    ..Default::default()
                };
            }
        };
        let (activity, error) = match Activity::load(&path, &items) {
            Ok(data) => (data, None),
            Err(error) => (Activity::default(), Some(error)),
        };
        Self {
            path: Some(path),
            items,
            activity,
            error,
            ..Default::default()
        }
    }

    pub fn update(&mut self, profile: Profile, remove: bool) -> Result<(), String> {
        let path = self.path.as_deref().ok_or("RDP 配置不可用，仍可直接连接")?;
        let items = profiles::update(path, &self.items, profile, remove)?;
        self.collapsed
            .retain(|group| items.iter().any(|item| &item.group == group));
        self.items = items;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_profiles_keep_their_defaults_and_shape() {
        let legacy = serde_json::json!({
            "id":Uuid::new_v4(),"address":"pc:3389","username":"alice","name":"","group":""
        });
        let profile: Profile = serde_json::from_value(legacy.clone()).unwrap();
        assert!(!profile.audio && !profile.dual_monitor);
        assert_eq!(serde_json::to_value(profile).unwrap(), legacy);
    }

    #[test]
    fn direct_hosts_and_ports() {
        for (input, expected) in [
            (" DESKTOP-1 ", "desktop-1:3389"),
            ("host.example.com:3391", "host.example.com:3391"),
            ("192.0.2.1", "192.0.2.1:3389"),
            ("2001:db8::1", "[2001:db8::1]:3389"),
            ("[::1]:3390", "[::1]:3390"),
        ] {
            assert_eq!(Target::parse(input, 3389).unwrap().endpoint(), expected);
        }
    }
    #[test]
    fn malformed_or_ambiguous_targets_are_rejected() {
        for input in [
            "",
            ":123",
            "host:",
            "host:0",
            "host:65536",
            "host:-1",
            "user@host",
            "https://host/path",
            "-opt",
            "a b",
            "example\nother",
            "192.0.2.999",
            "host:1:2",
            "host..",
            "host\n",
            "[fe80::1%12]:3389",
        ] {
            assert!(Target::parse(input, 3389).is_err(), "{input}");
        }
    }
}
