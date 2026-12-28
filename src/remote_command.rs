//! Configuration writes go through Incus so it owns certificate handling,
//! defaults and the on-disk schema. VM traffic never goes through a subprocess.
use crate::incus_remote::{self, Entry};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::process::Command;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Add,
    Rename,
    Address,
    Default,
    Remove,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Self::Add => "添加远端",
            Self::Rename => "重命名",
            Self::Address => "修改地址",
            Self::Default => "设为默认",
            Self::Remove => "移除",
        }
    }
}

pub struct Change {
    pub action: Action,
    pub name: String,
    pub value: String,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['-', '.'])
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

impl Change {
    pub fn validate(&self, entries: &[Entry], active: &str) -> Result<(), String> {
        let existing = |name: &str| entries.iter().find(|e| e.name == name);
        if !valid_name(&self.name) {
            return Err("请输入有效的远端名称".into());
        }
        if self.action == Action::Add {
            if existing(&self.name).is_some() || self.name == "local" {
                return Err("远端名称已存在".into());
            }
        } else {
            let entry = existing(&self.name).ok_or("远端已不存在，请刷新")?;
            if self.name == "local" && self.action != Action::Default {
                return Err("不能修改内置 local 远端".into());
            }
            if self.action == Action::Remove && (entry.default || active == self.name) {
                return Err("请先切换到其他远端，并将其他远端设为默认".into());
            }
        }
        match self.action {
            Action::Add if !self.value.starts_with("https://") => {
                // Only positional trust tokens, never arbitrary CLI options or paths.
                if self.value.len() < 64
                    || self.value.len() > 16384
                    || !self
                        .value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
                {
                    return Err("请粘贴 Incus 信任令牌或输入 https://主机:端口".into());
                }
            }
            Action::Address | Action::Add => {
                incus_remote::parse_address(&self.value)?;
            }
            Action::Rename
                if !valid_name(&self.value)
                    || self.value == "local"
                    || existing(&self.value).is_some() =>
            {
                return Err("新名称无效或已被使用".into());
            }
            _ => {}
        }
        Ok(())
    }

    fn args(&self) -> Vec<&str> {
        match self.action {
            Action::Add => vec!["add", "--auth-type=tls", &self.name, &self.value],
            Action::Rename => vec!["rename", &self.name, &self.value],
            Action::Address => vec!["set-url", &self.name, &self.value],
            Action::Default => vec!["switch", &self.name],
            Action::Remove => vec!["remove", &self.name],
        }
    }

    pub async fn run(&self) -> Result<(), String> {
        // Finder doesn't normally put Homebrew on PATH.
        let binary = [
            "/opt/homebrew/bin/incus",
            "/usr/local/bin/incus",
            "/usr/bin/incus",
        ]
        .into_iter()
        .find(|path| Path::new(path).is_file())
        .unwrap_or("incus");
        self.execute(binary, &incus_remote::config_dir()?).await
    }

    async fn execute(&self, binary: &str, dir: &Path) -> Result<(), String> {
        let mut command = Command::new(binary);
        command
            .env("INCUS_CONF", dir)
            .arg("remote")
            .args(self.args())
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(45), command.output())
            .await
            .map_err(|_| "Incus 命令超时，请刷新并核对配置")?
            .map_err(|e| format!("无法运行 Incus CLI，请检查安装：{e}"))?;
        if output.status.success() {
            return Ok(());
        }
        if self.action == Action::Add && !self.value.starts_with("https://") {
            return Err(
                "添加失败，请检查名称、网络和令牌有效期。请勿重复使用已消费的令牌。".into(),
            );
        }
        let message = String::from_utf8_lossy(&output.stderr);
        Err(format!(
            "{}失败：{}",
            self.action.label(),
            message.trim().chars().take(240).collect::<String>()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(action: Action, name: &str, value: &str) -> Change {
        Change {
            action,
            name: name.into(),
            value: value.into(),
        }
    }

    #[test]
    fn protected_servers_and_bad_inputs() {
        let entries = ["local", "main", "lab", "other"].map(|name| Entry {
            name: name.into(),
            address: "".into(),
            default: name == "main",
        });
        let check = |a, n, v| change(a, n, v).validate(&entries, "lab");
        for name in ["local", "main", "lab"] {
            assert!(check(Action::Remove, name, "").is_err());
        }
        assert!(check(Action::Remove, "other", "").is_ok());
        assert!(check(Action::Rename, "other", "lab").is_err());
        assert!(check(Action::Rename, "lab", "renamed").is_ok());
        for name in ["../bad", "--debug", "", "local", "other"] {
            assert!(check(Action::Add, name, "https://host:8443").is_err());
        }
        for value in [
            "http://host:8443",
            "https://host:0",
            "https://user@host:8443",
            "https://host:8443/path",
            "--accept-certificate",
        ] {
            assert!(check(Action::Add, "new", value).is_err());
        }
        assert!(check(Action::Add, "new", "https://[::1]:8443").is_ok());
        assert_eq!(
            incus_remote::parse_address("https://[::1]:8443/").unwrap(),
            ("::1".to_owned(), 8443)
        );
        let token = "a".repeat(128);
        assert!(check(Action::Add, "new", &token).is_ok());
        assert_eq!(
            change(Action::Add, "new", &token).args(),
            ["add", "--auth-type=tls", "new", &token]
        );
    }

    #[tokio::test]
    #[ignore = "requires the Incus CLI, uses a disposable INCUS_CONF"]
    async fn cli_updates_an_isolated_config() {
        let dir = std::env::temp_dir().join(format!(
            "inm-cli-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("config.yml");
        std::fs::write(&path,"default-remote: local\nremotes:\n  local: {addr: 'unix://', protocol: incus}\n  lab: {addr: 'https://127.0.0.1:8443', protocol: incus}\n").unwrap();
        let read = || {
            serde_yaml::from_str::<serde_yaml::Value>(&std::fs::read_to_string(&path).unwrap())
                .unwrap()
        };
        change(Action::Address, "lab", "https://127.0.0.1:9999")
            .execute("incus", &dir)
            .await
            .unwrap();
        change(Action::Rename, "lab", "newlab")
            .execute("incus", &dir)
            .await
            .unwrap();
        change(Action::Default, "newlab", "")
            .execute("incus", &dir)
            .await
            .unwrap();
        assert_eq!(read()["default-remote"], "newlab");
        assert_eq!(
            read()["remotes"]["newlab"]["addr"],
            "https://127.0.0.1:9999"
        );
        change(Action::Default, "local", "")
            .execute("incus", &dir)
            .await
            .unwrap();
        change(Action::Remove, "newlab", "")
            .execute("incus", &dir)
            .await
            .unwrap();
        assert!(read()["remotes"]["newlab"].is_null());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
