//! Direct desktop endpoints and atomic profile storage shared by RDP and VNC.
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq)]
pub enum Action {
    Save,
    Connect,
    SaveConnect,
    Delete,
}
impl Action {
    pub fn connects(self) -> bool {
        matches!(self, Self::Connect | Self::SaveConnect)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Target {
    pub host: String,
    pub port: u16,
}

impl Target {
    pub const LIMIT: usize = 8;

    // Keep the original single-address string representation for existing
    // files, identity checks, search and Keychain bindings.
    pub fn list(text: &str, port: u16) -> Result<Vec<Self>, String> {
        if text.len() > 4096 {
            return Err("地址列表过长".into());
        }
        let mut targets = Vec::new();
        for part in text.split([',', '，']) {
            let target = Self::parse(part, port)?;
            if !targets.contains(&target) {
                if targets.len() == Self::LIMIT {
                    return Err(format!("同一台电脑最多填写 {} 个地址", Self::LIMIT));
                }
                targets.push(target);
            }
        }
        Ok(targets)
    }

    pub fn normalize(text: &str, port: u16) -> Result<String, String> {
        Ok(Self::list(text, port)?
            .iter()
            .map(Self::endpoint)
            .collect::<Vec<_>>()
            .join(", "))
    }

    /// Only the winner receives a protocol handshake. Dropping the remaining
    /// futures cancels their sockets, including when the owning tab closes.
    pub async fn dial(targets: Vec<Self>) -> std::io::Result<(Self, tokio::net::TcpStream)> {
        use futures::{StreamExt, stream::FuturesUnordered};
        use std::{io::Error, time::Duration};
        let count = targets.len();
        let mut attempts = targets
            .into_iter()
            .map(|target| async move {
                let socket =
                    tokio::net::TcpStream::connect((target.host.as_str(), target.port)).await?;
                Ok::<_, Error>((target, socket))
            })
            .collect::<FuturesUnordered<_>>();
        let race = async {
            while let Some(result) = attempts.next().await {
                if result.is_ok() || count == 1 {
                    return result;
                }
            }
            Err(Error::other(format!("全部 {count} 个地址均无法连接")))
        };
        if count == 1 {
            return race.await;
        }
        tokio::time::timeout(Duration::from_secs(5), race)
            .await
            .map_err(|_| Error::other(format!("尝试 {count} 个地址均未能在 5 秒内连接")))?
    }

    pub fn parse(address: &str, default_port: u16) -> Result<Self, String> {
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
                port: default_port,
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
            None => (address, default_port),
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

pub fn config_path(file: &str) -> Option<PathBuf> {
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
    Some(root.join("inm").join(file))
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
                    return Err(format!("无法锁定配置文件 · {error}"));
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

pub trait SavedProfile: Clone + PartialEq + Serialize + DeserializeOwned {
    const PROTOCOL: &'static str;
    fn id(&self) -> Uuid;
    fn sort_key(&self) -> (&str, &str);
    fn validate(&self) -> Result<(), String>;
}

pub fn read<P: SavedProfile>(path: &Path) -> Result<Vec<P>, String> {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err.to_string()),
    };
    let items: Vec<P> =
        serde_json::from_slice(&data).map_err(|_| format!("{} 配置格式无效", P::PROTOCOL))?;
    let mut ids = std::collections::HashSet::new();
    for p in &items {
        if !ids.insert(p.id()) {
            return Err(format!("{} 配置 ID 重复", P::PROTOCOL));
        }
        p.validate()?;
    }
    Ok(items)
}

pub fn update<P: SavedProfile>(
    path: &Path,
    original: &[P],
    profile: P,
    remove: bool,
) -> Result<Vec<P>, String> {
    let dir = path.parent().ok_or("配置路径无效")?;
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let _lock = ProfileLock::acquire(dir)?;
    if read::<P>(path)? != original {
        return Err("配置已在外部更改，请重启后再编辑".into());
    }
    let mut items = original.to_vec();
    items.retain(|p| p.id() != profile.id());
    if !remove {
        profile.validate()?;
        items.push(profile)
    }
    items.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));
    stage(dir, &items)?
        .persist(path)
        .map_err(|e| e.error.to_string())?;
    Ok(items)
}

pub(crate) fn stage(dir: &Path, items: &impl Serialize) -> Result<tempfile::NamedTempFile, String> {
    let file = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    serde_json::to_writer_pretty(&file, items).map_err(|e| e.to_string())?;
    file.as_file().sync_all().map_err(|e| e.to_string())?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn multiple_addresses_preserve_ports_order_and_single_address_identity() {
        assert_eq!(
            Target::normalize(" OFFICE, [::1]:3390，office:3389, 192.0.2.7", 3389).unwrap(),
            "office:3389, [::1]:3390, 192.0.2.7:3389"
        );
        assert_eq!(Target::normalize("DESK", 5900).unwrap(), "desk:5900");
        for bad in [
            "a,",
            ",b",
            "a,,b",
            "a,b:0",
            "a,b,c,d,e,f,g,h,i",
            "x,https://y",
        ] {
            assert!(Target::normalize(bad, 5900).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn only_the_winning_socket_is_kept_and_errors_are_bounded() {
        use tokio::{io::AsyncReadExt, net::TcpListener};
        let down = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!(
            "{}, {}",
            down.local_addr().unwrap(),
            up.local_addr().unwrap()
        );
        drop(down);
        let targets = Target::list(&address, 5900).unwrap();
        let (selected, socket) = Target::dial(targets.clone()).await.unwrap();
        assert_eq!(selected, targets[1]);
        let (mut other, addr) = up.accept().await.unwrap();
        assert_eq!(socket.local_addr().unwrap(), addr);
        drop(socket);
        assert_eq!(other.read(&mut [0u8; 1]).await.unwrap(), 0);
        drop(up);
        assert!(
            Target::dial(targets)
                .await
                .unwrap_err()
                .to_string()
                .contains("2 个地址")
        );
    }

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
}
