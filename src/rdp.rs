//! Direct Windows Remote Desktop targets are independent of Incus remotes.
mod activity;
pub use activity::{Activity, Change};
use std::net::{IpAddr, SocketAddr};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Target {
    pub host: String,
    pub port: u16,
}

impl Target {
    pub fn parse(address: &str) -> Result<Self, String> {
        if address.chars().any(char::is_control) || address.contains('%') {
            return Err("地址不能包含控制字符或区域标识".into());
        }
        let address = address.trim();
        if let Ok(socket) = address.parse::<SocketAddr>() {
            if socket.port() == 0 {
                return Err("端口必须在 1–65535 之间".into());
            }
            return Ok(Self {
                host: socket.ip().to_string(),
                port: socket.port(),
            });
        }
        let literal = address
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(address);
        if let Ok(ip) = literal.parse::<IpAddr>() {
            return Ok(Self {
                host: ip.to_string(),
                port: 3389,
            });
        }
        let (host, port) = match address.split_once(':') {
            Some((host, port)) => {
                if !port.bytes().all(|c| c.is_ascii_digit()) {
                    return Err("端口必须为数字，IPv6 地址加端口时请使用 [地址]:端口".into());
                }
                (
                    host,
                    port.parse::<u16>()
                        .ok()
                        .filter(|p| *p > 0)
                        .ok_or("端口必须在 1–65535 之间")?,
                )
            }
            None => (address, 3389),
        };
        let host = host.strip_suffix('.').unwrap_or(host);
        if host.is_empty()
            || host.len() > 253
            || host.split('.').any(|label| {
                label.is_empty()
                    || label.len() > 63
                    || label.starts_with('-')
                    || label.ends_with('-')
                    || !label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })
            || host.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                && host.parse::<IpAddr>().is_err()
        {
            return Err("请输入主机名或 IP 地址，可附加 :端口".into());
        }
        Ok(Self {
            host: host.to_ascii_lowercase(),
            port,
        })
    }
    pub fn endpoint(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

use serde::{Deserialize, Serialize};
use std::fs;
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
        let address = Target::parse(address)?.endpoint();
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

fn config_path() -> Option<PathBuf> {
    let root = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|home| {
                    home.join(if cfg!(target_os = "macos") {
                        "Library/Application Support"
                    } else {
                        ".config"
                    })
                })
        })?;
    Some(root.join("inm/rdp.json"))
}

fn read(path: &Path) -> Result<Vec<Profile>, String> {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err.to_string()),
    };
    let items: Vec<Profile> =
        serde_json::from_slice(&data).map_err(|_| "RDP 配置格式无效".to_string())?;
    let mut ids = std::collections::HashSet::new();
    for p in &items {
        if !ids.insert(p.id) {
            return Err("RDP 配置 ID 重复".into());
        }
        Profile::new(Some(p.id), &p.address, &p.username, &p.name, &p.group)?;
    }
    Ok(items)
}

pub(crate) struct ProfileLock(fs::File);

impl ProfileLock {
    pub(crate) fn acquire(dir: &Path) -> Result<Self, String> {
        let lock = fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("rdp.lock"))
            .map_err(|e| e.to_string())?;
        // Profile saves and first-frame history writes can coincide. Both
        // run on background workers. Bound the wait if another client stalls.
        let started = std::time::Instant::now();
        loop {
            match lock.try_lock() {
                Ok(()) => return Ok(Self(lock)),
                Err(fs::TryLockError::WouldBlock)
                    if started.elapsed() < std::time::Duration::from_millis(150) =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(5))
                }
                Err(fs::TryLockError::WouldBlock) => return Err("配置正在写入，请重试".into()),
                Err(fs::TryLockError::Error(error)) => {
                    return Err(format!("无法锁定 RDP 配置文件 · {error}"));
                }
            }
        }
    }
}

impl Drop for ProfileLock {
    fn drop(&mut self) {
        // Closing one descriptor alone can leave flock held by a duplicate
        // (e.g. in a child between fork and exec). End this transaction now.
        let _ = self.0.unlock();
    }
}

impl RdpProvider {
    pub fn profiles_path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn load() -> Self {
        Self::open(config_path())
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
        let dir = path.parent().ok_or("配置路径无效")?;
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let _lock = ProfileLock::acquire(dir)?;
        if read(path)? != self.items {
            return Err("配置已在外部更改，请重启后再编辑".into());
        }
        let mut items = self.items.clone();
        items.retain(|p| p.id != profile.id);
        if !remove {
            items.push(profile)
        }
        items.sort_by(|a, b| (&a.group, a.title()).cmp(&(&b.group, b.title())));
        let file = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
        serde_json::to_writer_pretty(&file, &items).map_err(|e| e.to_string())?;
        file.as_file().sync_all().map_err(|e| e.to_string())?;
        file.persist(path).map_err(|e| e.error.to_string())?;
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
    fn profile_lock_excludes_writers_and_releases_even_with_a_duplicate_handle() {
        let dir = tempfile::tempdir().unwrap();
        let lock = ProfileLock::acquire(dir.path()).unwrap();
        let duplicate = lock.0.try_clone().unwrap();
        assert!(matches!(ProfileLock::acquire(dir.path()), Err(e) if e == "配置正在写入，请重试"));
        drop(lock);
        let _next = ProfileLock::acquire(dir.path()).unwrap();
        drop(duplicate);
    }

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
            assert_eq!(Target::parse(input).unwrap().endpoint(), expected);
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
            assert!(Target::parse(input).is_err(), "{input}");
        }
    }
}
