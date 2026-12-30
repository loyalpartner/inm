//! Custom bindings always require the platform modifier. Unmodified keys
//! belong to the guest, including during normal text input.
use gpui::Keystroke;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{ErrorKind, Write},
    path::Path,
};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    New,
    Palette,
    Search,
    Refresh,
    Sidebar,
    Split,
    Copy,
    Save,
    Fullscreen,
    Diagnostics,
    Close,
}

use Action::*;

pub(crate) const ACTIONS: [(Action, &str, &str); 11] = [
    (New, "新建 RDP 连接", "cmd-n"),
    (Palette, "快速跳转", "cmd-p"),
    (Search, "搜索实例", "cmd-f"),
    (Refresh, "刷新远端", "cmd-r"),
    (Sidebar, "侧栏 / 全屏工具栏", "cmd-b"),
    (Split, "分屏 / 合并", "cmd-d"),
    (Copy, "截图复制", "cmd-shift-s"),
    (Save, "截图另存为", "cmd-alt-shift-s"),
    (Fullscreen, "进入 / 退出全屏", "cmd-ctrl-f"),
    (Diagnostics, "会话诊断", "cmd-i"),
    (Close, "关闭标签", "cmd-w"),
];

#[derive(Clone, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub(crate) struct Bindings(BTreeMap<Action, String>);

fn chord(key: &Keystroke) -> Option<String> {
    let m = key.modifiers;
    if !m.platform
        || m.function
        || key.key.len() != 1
        || !key.key.as_bytes()[0].is_ascii_alphabetic()
    {
        return None;
    }
    let mut text = String::from("cmd-");
    if m.control {
        text.push_str("ctrl-");
    }
    if m.alt {
        text.push_str("alt-");
    }
    if m.shift {
        text.push_str("shift-");
    }
    text.push_str(&key.key.to_ascii_lowercase());
    Some(text)
}

fn validate_chord(code: &str) -> Result<(), String> {
    if matches!(
        code,
        "cmd-c"
            | "cmd-v"
            | "cmd-x"
            | "cmd-s"
            | "cmd-a"
            | "cmd-z"
            | "cmd-y"
            | "cmd-m"
            | "cmd-h"
            | "cmd-q"
            | "cmd-shift-q"
            | "cmd-alt-q"
            | "cmd-alt-shift-q"
            | "cmd-alt-h"
            | "cmd-alt-m"
    ) {
        return Err("这个组合由系统或远程桌面使用，请换一个".into());
    }
    Ok(())
}

impl Bindings {
    pub fn find(&self, key: &Keystroke) -> Option<Action> {
        let code = chord(key)?;
        ACTIONS
            .iter()
            .find(|(a, _, default)| self.0.get(a).map_or(*default, String::as_str) == code)
            .map(|v| v.0)
    }
    pub fn label(&self, a: Action) -> String {
        let code = self
            .0
            .get(&a)
            .map(String::as_str)
            .unwrap_or_else(|| ACTIONS.iter().find(|v| v.0 == a).unwrap().2);
        let mut out = String::new();
        if code.contains("ctrl-") {
            out.push('⌃');
        }
        if code.contains("alt-") {
            out.push('⌥');
        }
        out.push('⌘');
        if code.contains("shift-") {
            out.push('⇧');
        }
        out.push(code.chars().last().unwrap().to_ascii_uppercase());
        out
    }
    pub fn assign(&mut self, a: Action, key: &Keystroke) -> Result<(), String> {
        let code = chord(key).ok_or("请使用 ⌘ 加英文字母，可搭配 ⌃、⌥ 或 ⇧")?;
        validate_chord(&code)?;
        if let Some(other) = self.find(key).filter(|old| *old != a) {
            let name = ACTIONS.iter().find(|v| v.0 == other).unwrap().1;
            return Err(format!("该组合已用于「{name}」"));
        }
        self.0.insert(a, code);
        Ok(())
    }

    fn decode(data: &[u8]) -> Result<Self, String> {
        let values: Self = serde_json::from_slice(data).map_err(|_| "快捷键文件格式错误")?;
        // Compare actual bindings, including defaults omitted from the file.
        // Display labels are presentation only and can change independently.
        let mut distinct = std::collections::HashSet::new();
        for (action, _, default) in ACTIONS {
            let code = values.0.get(&action).map_or(default, String::as_str);
            let key = Keystroke::parse(code).map_err(|_| "无效的快捷键")?;
            if chord(&key).as_deref() != Some(code) {
                return Err("无效的快捷键".into());
            }
            validate_chord(code)?;
            if !distinct.insert(code) {
                return Err("快捷键配置有冲突".into());
            }
        }
        Ok(values)
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        match fs::read(path) {
            Ok(bytes) => Self::decode(&bytes),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn save(&self, path: &Path, previous: &Self) -> Result<(), String> {
        let dir = path.parent().ok_or("配置目录不可用")?;
        let io = |e: std::io::Error| format!("写入快捷键失败 · {e}");
        fs::create_dir_all(dir).map_err(io)?;
        let _lock = crate::profiles::ProfileLock::acquire(dir)?;
        if &Self::load(path)? != previous {
            return Err("其他窗口已更改快捷键，请重启后再编辑".into());
        }
        let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(io)?;
        let data = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        tmp.write_all(&data).map_err(io)?;
        tmp.as_file().sync_all().map_err(io)?;
        tmp.persist(path).map_err(|e| io(e.error))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(text: &str) -> Keystroke {
        Keystroke::parse(text).unwrap()
    }
    #[test]
    fn bindings_are_unique_and_keep_guest_shortcuts_available() {
        let mut keys = Bindings::default();
        for &(action, _, default) in &ACTIONS {
            assert_eq!(keys.find(&key(default)), Some(action));
        }
        for invalid in [
            "k",
            "cmd-p",
            "cmd-c",
            "cmd-v",
            "cmd-a",
            "cmd-q",
            "cmd-1",
            "cmd-shift-s",
        ] {
            assert!(keys.assign(New, &key(invalid)).is_err(), "{invalid}");
        }
        keys.assign(New, &key("cmd-shift-k")).unwrap();
        assert_eq!(keys.find(&key("cmd-n")), None);
        assert_eq!(keys.find(&key("cmd-shift-k")), Some(New));
        assert!(Bindings::decode(br#"{"new":"cmd-v"}"#).is_err());
        assert!(Bindings::decode(br#"{"new":"cmd-p"}"#).is_err());
        assert!(Bindings::decode(br#"{"new":"cmd-"}"#).is_err());
    }
    #[test]
    fn concurrent_edits_cannot_overwrite_saved_bindings() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("shortcuts.json");
        let initial = Bindings::load(&path).unwrap();
        let mut keys = initial.clone();
        keys.assign(Copy, &key("cmd-shift-k")).unwrap();
        keys.save(&path, &initial).unwrap();
        assert!(initial.save(&path, &initial).is_err());
        assert_eq!(Bindings::load(&path).unwrap(), keys);
        initial.save(&path, &keys).unwrap();
        assert_eq!(Bindings::load(&path).unwrap(), initial);
    }
}
