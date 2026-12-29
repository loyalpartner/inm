//! Passwords are never part of a serializable Profile. A random reference
//! and the exact endpoint and account bind one keychain item to a profile.
use crate::rdp::{Profile, RdpProvider};
use uuid::Uuid;
use zeroize::Zeroizing;

type Secret = Zeroizing<String>;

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

pub struct Request {
    pub action: Action,
    pub profile: Profile,
    pub remember: bool,
    pub password: Secret,
}

pub struct Prepared {
    pub profile: Profile,
    pub password: Secret,
    pub warning: Option<String>,
}

trait Vault {
    fn read(&self, key: &str) -> Result<Secret, String>;
    fn write(&self, key: &str, value: &str) -> Result<(), String>;
    fn delete(&self, key: &str) -> Result<(), String>;
}

struct System;

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use security_framework::passwords::{
        delete_generic_password, get_generic_password, set_generic_password,
    };

    const SERVICE: &str = "dev.loyalpartner.inm.rdp";
    impl Vault for System {
        fn read(&self, key: &str) -> Result<Secret, String> {
            let data = get_generic_password(SERVICE, key)
                .map_err(|_| "无法读取钥匙串，请输入密码后重新保存")?;
            String::from_utf8(data)
                .map(Zeroizing::new)
                .map_err(|_| "钥匙串密码格式无效".into())
        }
        fn write(&self, key: &str, value: &str) -> Result<(), String> {
            set_generic_password(SERVICE, key, value.as_bytes())
                .map_err(|_| "无法保存到钥匙串，请检查访问权限".into())
        }
        fn delete(&self, key: &str) -> Result<(), String> {
            match delete_generic_password(SERVICE, key) {
                Ok(()) => Ok(()),
                Err(e) if e.code() == -25300 => Ok(()), // errSecItemNotFound
                Err(_) => Err("未能清除旧密码，请在“钥匙串访问”中移除对应的 inm RDP 条目".into()),
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
impl Vault for System {
    fn read(&self, _: &str) -> Result<Secret, String> {
        Err("请手动输入密码".into())
    }
    fn write(&self, _: &str, _: &str) -> Result<(), String> {
        Err("本平台暂不支持保存密码".into())
    }
    fn delete(&self, _: &str) -> Result<(), String> {
        Err("请在原 Mac 上删除钥匙串条目".into())
    }
}

fn key(p: &Profile) -> Option<String> {
    p.credential
        .map(|token| format!("{} {} {} {}", p.id, token, p.address, p.username))
}

impl Request {
    pub fn run(self, provider: &mut RdpProvider) -> Result<Prepared, String> {
        self.prepare(provider, &System)
    }

    fn prepare(self, provider: &mut RdpProvider, vault: &impl Vault) -> Result<Prepared, String> {
        let Self {
            action,
            mut profile,
            remember,
            mut password,
        } = self;
        let previous = provider.items.iter().find(|item| item.id == profile.id);
        let old = previous.and_then(key);
        profile.credential = previous
            .filter(|item| item.address == profile.address && item.username == profile.username)
            .and_then(|item| item.credential);
        let remember = remember && action != Action::Delete;
        let replace = remember && !password.is_empty();
        if action.connects() && password.is_empty() {
            if let Some(existing) = key(&profile).filter(|_| remember) {
                password = vault.read(&existing)?;
            }
            if password.is_empty() {
                return Err("请输入 Windows 登录密码".into());
            }
        }
        if action == Action::Connect {
            // Connecting without saving must never modify an existing secret.
            if previous != Some(&profile) {
                profile.id = Uuid::new_v4();
                profile.credential = None;
            }
            return Ok(Prepared {
                profile,
                password,
                warning: None,
            });
        }
        if !remember {
            profile.credential = None
        } else if replace {
            profile.credential = Some(Uuid::new_v4());
            vault.write(&key(&profile).unwrap(), &password)?;
        } else if profile.credential.is_none() {
            return Err("请先输入要保存到钥匙串的密码".into());
        }
        let next = key(&profile);
        // Write a new item rather than overwriting the only copy. If a
        // concurrent file edit rejects this save we can undo just our item.
        if let Err(error) = provider.update(profile.clone(), action == Action::Delete) {
            if replace
                && let Some(new) = next
                && let Err(cleanup) = vault.delete(&new)
            {
                return Err(format!("{error} · {cleanup}"));
            }
            return Err(error);
        }
        let warning = old
            .filter(|item| Some(item) != next.as_ref())
            .and_then(|item| vault.delete(&item).err());
        Ok(Prepared {
            profile,
            password,
            warning,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, collections::HashMap};

    // The tests never access a user's login keychain.
    #[derive(Default)]
    struct Memory(RefCell<HashMap<String, String>>);
    impl Vault for Memory {
        fn read(&self, key: &str) -> Result<Secret, String> {
            self.0
                .borrow()
                .get(key)
                .cloned()
                .map(Zeroizing::new)
                .ok_or("not found".into())
        }
        fn write(&self, key: &str, value: &str) -> Result<(), String> {
            self.0.borrow_mut().insert(key.into(), value.into());
            Ok(())
        }
        fn delete(&self, key: &str) -> Result<(), String> {
            self.0.borrow_mut().remove(key);
            Ok(())
        }
    }

    fn request(action: Action, profile: &Profile, password: &str) -> Request {
        Request {
            action,
            profile: profile.clone(),
            remember: true,
            password: Zeroizing::new(password.into()),
        }
    }

    #[test]
    fn keychain_requires_the_same_profile_endpoint_and_user() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("rdp.json");
        let mut db = RdpProvider::open(Some(file.clone()));
        let vault = Memory::default();
        let mut p = Profile::new(None, "pc", "domain\\user", "Work", "").unwrap();
        request(Action::Connect, &p, "temporary")
            .prepare(&mut db, &vault)
            .unwrap();
        assert!(vault.0.borrow().is_empty() && !file.exists());
        p = request(Action::SaveConnect, &p, "fixture-secret")
            .prepare(&mut db, &vault)
            .unwrap()
            .profile;
        assert!(
            !std::fs::read_to_string(&file)
                .unwrap()
                .contains("fixture-secret")
        );
        for field in 0..3 {
            let mut changed = p.clone();
            match field {
                0 => changed.id = Uuid::new_v4(),
                1 => changed.address = "pc:3390".into(),
                _ => changed.username = "other".into(),
            }
            assert!(
                request(Action::Connect, &changed, "")
                    .prepare(&mut db, &vault)
                    .is_err()
            );
        }
        p.name = "Renamed".into();
        request(Action::Save, &p, "")
            .prepare(&mut db, &vault)
            .unwrap();
        let result = request(Action::Connect, &p, "")
            .prepare(&mut db, &vault)
            .unwrap();
        assert_eq!(result.password.as_str(), "fixture-secret");
        p.username = "another".into();
        p = request(Action::Save, &p, "replacement")
            .prepare(&mut db, &vault)
            .unwrap()
            .profile;
        assert_eq!(vault.0.borrow().len(), 1);
        assert_eq!(
            vault.read(&key(&p).unwrap()).unwrap().as_str(),
            "replacement"
        );
        request(Action::Delete, &p, "")
            .prepare(&mut db, &vault)
            .unwrap();
        assert!(vault.0.borrow().is_empty());
    }

    #[test]
    fn failed_save_rolls_back_only_the_new_secret_and_unchecking_forgets() {
        let dir = tempfile::tempdir().unwrap();
        let mut db = RdpProvider::open(Some(dir.path().join("rdp.json")));
        let vault = Memory::default();
        let p = Profile::new(None, "pc", "user", "", "").unwrap();
        let p = request(Action::Save, &p, "original")
            .prepare(&mut db, &vault)
            .unwrap()
            .profile;
        let mut stale = db.clone();
        let mut renamed = p.clone();
        renamed.group = "team".into();
        request(Action::Save, &renamed, "")
            .prepare(&mut db, &vault)
            .unwrap();
        assert!(
            request(Action::Save, &p, "obsolete")
                .prepare(&mut stale, &vault)
                .is_err()
        );
        assert_eq!(vault.0.borrow().len(), 1);
        assert_eq!(vault.read(&key(&p).unwrap()).unwrap().as_str(), "original");
        let mut forget = request(Action::Save, &renamed, "");
        forget.remember = false;
        forget.prepare(&mut db, &vault).unwrap();
        assert!(vault.0.borrow().is_empty());
        assert!(db.items[0].credential.is_none());
    }
}
