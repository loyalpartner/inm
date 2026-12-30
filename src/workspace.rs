//! Layout only. Restoring a tab must never open a transport or read a credential.
use crate::{Overlay, Resource, VmId, Workspace, profiles, session};
use gpui::{Context, Window};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Serialize, Deserialize)]
enum SavedTab {
    Rdp(uuid::Uuid),
    Vnc(uuid::Uuid),
    Incus {
        remote: String,
        endpoint: [u8; 32],
        project: String,
        name: String,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Layout {
    tabs: Vec<SavedTab>,
    active: Option<usize>,
    split: Option<[usize; 2]>,
    sidebar_visible: bool,
}

pub(super) struct LayoutFile {
    path: PathBuf,
    original: Option<Vec<u8>>,
}

fn read(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

impl Workspace {
    pub(crate) fn toggle_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() < 2 {
            return;
        }
        let Some(index) = self
            .tabs
            .iter()
            .position(|t| Some(&t.id) == self.active.as_ref())
        else {
            return;
        };
        self.release_input();
        self.split = if self.split.is_some() {
            None
        } else {
            let other = if index + 1 < self.tabs.len() {
                index + 1
            } else {
                index - 1
            };
            Some([self.tabs[index].serial, self.tabs[other].serial])
        };
        self.refresh_visibility();
        if matches!(self.overlay, Overlay::Fullscreen(_)) {
            self.overlay = Overlay::None;
        }
        window.focus(&self.console_focus);
        cx.notify();
    }

    pub(crate) fn reorder_tab(&mut self, from: u64, to: u64) {
        let index = |serial| self.tabs.iter().position(|t| t.serial == serial);
        let (Some(a), Some(b)) = (index(from), index(to)) else {
            return;
        };
        if a == b {
            return;
        }
        if self.tabs[a].id.group() == self.tabs[b].id.group() {
            let tab = self.tabs.remove(a);
            self.tabs.insert(b, tab);
        } else {
            // One header per group. A cross-group drop moves the whole run.
            let run = |i: usize| {
                let group = self.tabs[i].id.group();
                let same = |t: &crate::ConsoleTab| t.id.group() == group;
                self.tabs.iter().position(same).unwrap()
                    ..self.tabs.iter().rposition(same).unwrap() + 1
            };
            let src = run(a);
            let dst = run(b);
            if a < b {
                self.tabs[src.start..dst.end].rotate_left(src.len());
            } else {
                self.tabs[dst.start..src.end].rotate_right(src.len());
            }
        }
    }

    pub(crate) fn endpoint(&self, remote: &str) -> Option<[u8; 32]> {
        let entry = self.incus.remotes.iter().find(|r| r.name == remote)?;
        Some(Sha256::digest(entry.address.as_bytes()).into())
    }

    fn layout_snapshot(&self) -> Layout {
        let mut serials = Vec::new();
        let tabs = self
            .tabs
            .iter()
            .filter_map(|t| {
                let saved = match &t.id {
                    Resource::Vnc(p) => {
                        self.vnc
                            .items
                            .iter()
                            .find(|item| item.id == p.id && item.address == p.address)?;
                        SavedTab::Vnc(p.id)
                    }
                    Resource::Rdp(p) => {
                        self.rdp.items.iter().find(|item| item.same_target(p))?;
                        SavedTab::Rdp(p.id)
                    }
                    Resource::Incus { remote, vm } => SavedTab::Incus {
                        endpoint: self.endpoint(remote)?,
                        remote: remote.to_string(),
                        project: vm.project.to_string(),
                        name: vm.name.to_string(),
                    },
                };
                serials.push(t.serial);
                Some(saved)
            })
            .collect();
        let index = |serial| serials.iter().position(|v| *v == serial);
        Layout {
            tabs,
            active: self
                .active_tab()
                .and_then(|t| index(t.serial))
                .or_else(|| self.split.and_then(|p| p.into_iter().find_map(index))),
            split: self.split.and_then(|[a, b]| Some([index(a)?, index(b)?])),
            sidebar_visible: self.sidebar_visible,
        }
    }

    // An inert handle lets restored tabs share the regular retry path. A
    // saved profile edit can also replace the placeholder in its original pane.
    pub(crate) fn restore_tab(&mut self, id: Resource, previous: Option<u64>) -> u64 {
        self.next_session += 1;
        let serial = self.next_session;
        let focused = self
            .active_tab()
            .is_some_and(|t| Some(t.serial) == previous);
        if focused {
            self.wanted = Some(serial);
        }
        self.attach_or_replace_console(serial, id, session::ConsoleHandle::channel().0, previous);
        let tab = self.tabs.iter_mut().find(|t| t.serial == serial).unwrap();
        tab.restored = true;
        tab.disconnected = Some("上次工作区 · 尚未连接".into());
        serial
    }

    fn apply_layout(&mut self, layout: Layout) {
        let mut ids = vec![None; layout.tabs.len()];
        self.sidebar_visible = layout.sidebar_visible;
        for (index, saved) in layout.tabs.into_iter().enumerate() {
            let id = match saved {
                SavedTab::Vnc(uuid) => {
                    let Some(p) = self.vnc.items.iter().find(|p| p.id == uuid) else {
                        continue;
                    };
                    Resource::Vnc(Arc::new(p.clone()))
                }
                SavedTab::Rdp(uuid) => {
                    let Some(p) = self.rdp.items.iter().find(|p| p.id == uuid) else {
                        continue;
                    };
                    Resource::Rdp(Arc::new(p.clone()))
                }
                SavedTab::Incus {
                    remote,
                    endpoint,
                    project,
                    name,
                } => {
                    if self.endpoint(&remote) != Some(endpoint)
                        || project.is_empty()
                        || name.is_empty()
                    {
                        continue;
                    }
                    Resource::Incus {
                        remote: remote.into(),
                        vm: VmId {
                            project: project.into(),
                            name: name.into(),
                        },
                    }
                }
            };
            if self.is_open(&id) {
                continue;
            }
            let serial = self.restore_tab(id.clone(), None);
            ids[index] = Some((serial, id));
        }
        let get = |i: usize| ids.get(i).and_then(Option::as_ref);
        let active = layout
            .active
            .and_then(get)
            .or_else(|| layout.split.and_then(|p| p.into_iter().find_map(get)))
            .or_else(|| ids.iter().flatten().next());
        self.split = layout.split.and_then(|[a, b]| {
            let pair = [get(a)?.0, get(b)?.0];
            (a != b && pair.contains(&active?.0)).then_some(pair)
        });
        self.set_active(active.map(|(_, id)| id.clone()));
    }

    pub(super) fn restore_workspace(&mut self, remotes_loaded: bool) {
        let Some(path) = self
            .rdp
            .profiles_path()
            .or_else(|| self.vnc.profiles_path())
            .map(|p| p.with_file_name("workspace.json"))
        else {
            return;
        };
        let original = match read(&path) {
            Ok(bytes) => bytes,
            Err(error) => return self.report_error(format!("无法读取工作区 · {error}")),
        };
        if let Some(bytes) = &original {
            let Ok(layout) = serde_json::from_slice::<Layout>(bytes) else {
                return self.report_error("工作区文件无效，已保留原文件");
            };
            // Restore what we can, without replacing the layout if any of
            // its providers failed to load.
            let incomplete = layout.tabs.iter().any(|tab| match tab {
                SavedTab::Incus { .. } => !remotes_loaded,
                SavedTab::Vnc(_) => self.vnc.profiles_path().is_none(),
                SavedTab::Rdp(_) => self.rdp.profiles_path().is_none(),
            });
            self.apply_layout(layout);
            if incomplete {
                return self.report_error("部分连接配置无法读取，本次不保存工作区布局");
            }
        }
        self.layout = Some(LayoutFile { path, original });
    }

    pub(super) fn save_workspace(&mut self) {
        // Quit and window release may both fire. Commit at most once, and
        // never replace a newer layout saved by another process.
        let Some(file) = self.layout.take() else {
            return;
        };
        if let Err(e) = file.save(&self.layout_snapshot()) {
            eprintln!("无法保存工作区 · {e}");
        }
    }

    pub(crate) fn connect_restored_incus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab().filter(|t| t.restored) else {
            return;
        };
        let Resource::Incus { remote, .. } = &tab.id else {
            return;
        };
        if let Some(pending) = self.connecting.iter().find(|p| p.id == tab.id) {
            self.wanted = Some(pending.serial);
            return;
        }
        let id = tab.id.clone();
        let target = if remote == &self.incus.current_remote {
            self.incus.remote.clone()
        } else {
            self.configured_remote(remote)
        };
        match target {
            Ok(remote) => {
                self.next_session += 1;
                self.wanted = Some(self.next_session);
                self.connect_console(remote, id, self.next_session, false, window, cx);
            }
            Err(e) => {
                self.report_error(e);
                cx.notify();
            }
        }
    }
}

impl LayoutFile {
    fn save(self, layout: &Layout) -> Result<(), String> {
        let data = serde_json::to_vec_pretty(layout).map_err(|e| e.to_string())?;
        if self.original.as_ref() == Some(&data)
            || (self.original.is_none() && layout.tabs.is_empty() && layout.sidebar_visible)
        {
            return Ok(());
        }
        let dir = self.path.parent().ok_or("缺少配置目录")?;
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let _lock = profiles::ProfileLock::acquire(dir)?;
        if read(&self.path)? != self.original {
            return Err("其他窗口已更改工作区".into());
        }
        let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
        use std::io::Write;
        tmp.write_all(&data).map_err(|e| e.to_string())?;
        tmp.as_file().sync_all().map_err(|e| e.to_string())?;
        tmp.persist(self.path).map_err(|e| e.to_string())?;
        Ok(())
    }
}
