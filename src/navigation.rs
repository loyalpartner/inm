//! One navigation model for the sidebar and quick open. Session identity and
//! provider-specific commands remain with their respective providers.
mod activity;

use crate::{Choice, Resource, VmId, Workspace, profiles};
use activity::Ranking;
pub(crate) use activity::{Activity, Change};
use gpui::{Context, SharedString};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

#[derive(Default, Clone, Copy, Eq, PartialEq, Hash)]
pub(crate) enum Source {
    #[default]
    All,
    Incus,
    Rdp,
    Vnc,
}

pub(crate) struct Row {
    pub choice: Choice,
    pub key: Option<Key>,
    pub hint: Option<SharedString>,
}

#[derive(Default)]
pub(crate) struct Navigation {
    pub source: Source,
    pub activity: Activity,
    // Filter, sort and disambiguate only when the inventory or controls
    // change. Rendering a video frame must not repeat any of this work.
    pub rows: Vec<Row>,
    ranking: Ranking,
    config: Option<std::path::PathBuf>,
    write: Option<gpui::Task<()>>,
}

// UUIDs deserialize directly from v0.4.0's rdp-activity.json. Never persist
// the RDP address/account or a copy of the Incus remote configuration.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(crate) enum Key {
    Rdp(Uuid),
    Vnc {
        vnc: Uuid,
    },
    Incus {
        remote: String,
        endpoint: [u8; 32],
        project: String,
        name: String,
    },
}

impl Source {
    pub fn includes(self, key: &Key) -> bool {
        matches!(
            (self, key),
            (Self::All, _)
                | (Self::Incus, Key::Incus { .. })
                | (Self::Rdp, Key::Rdp(_))
                | (Self::Vnc, Key::Vnc { .. })
        )
    }
}

impl Workspace {
    fn choices(&self, source: Source, needle: &str) -> Vec<Choice> {
        let mut rows = Vec::new();
        if matches!(source, Source::All | Source::Incus) {
            rows.extend(self.matching_vms(needle).map(|(remote, vm)| Choice {
                id: Resource::Incus {
                    remote: remote.clone(),
                    vm: vm.id.clone(),
                },
                state: Some(vm.state),
                location: (!vm.location.is_empty()).then(|| vm.location.clone()),
            }));
        }
        if matches!(source, Source::All | Source::Rdp) {
            rows.extend(
                self.rdp
                    .items
                    .iter()
                    .filter(|p| p.matches(needle))
                    .map(|p| Choice::direct(Resource::Rdp(Arc::new(p.clone())))),
            );
        }
        if matches!(source, Source::All | Source::Vnc) {
            rows.extend(
                self.vnc
                    .items
                    .iter()
                    .filter(|p| p.matches(needle))
                    .map(|p| Choice::direct(Resource::Vnc(Arc::new(p.clone())))),
            );
        }
        rows
    }

    pub(super) fn refresh_palette(&mut self) {
        let Some(palette) = self.overlay.palette() else {
            return;
        };
        let needle = palette.query.trim().to_lowercase();
        let mut matches = self.choices(Source::All, &needle);
        let ranking = self.nav.activity.ranking();
        // Rank before truncating, even for inventories larger than the palette.
        matches.sort_by_cached_key(|row| {
            let name = row.id.name().to_lowercase();
            let exact = !needle.is_empty() && name == needle;
            (
                !row.available(),
                !exact,
                ranking.order(self.nav_key(&row.id).as_ref(), &self.nav.activity),
                name,
            )
        });
        matches.truncate(12);
        if let Some(palette) = self.overlay.palette_mut() {
            if palette.selected.is_none() {
                palette.selected = matches.first().map(|row| row.id.clone());
            }
            palette.rows = matches;
        }
    }

    // Freeze visit weights between explicit navigations. Neither a first
    // frame nor a background inventory refresh should move the clicked row.
    pub(crate) fn rank_sidebar(&mut self) {
        self.nav.ranking = self.nav.activity.ranking();
        self.rebuild_sidebar();
    }

    pub(crate) fn rebuild_sidebar(&mut self) {
        let choices = self.choices(self.nav.source, &self.filter.trim().to_lowercase());
        let hints = Resource::name_hints(choices.iter().map(|row| &row.id));
        let mut rows: Vec<_> = choices
            .into_iter()
            .zip(hints)
            .map(|(choice, hint)| Row {
                key: self.nav_key(&choice.id),
                choice,
                hint,
            })
            .collect();
        rows.sort_by_cached_key(|row| {
            (
                self.nav.ranking.order(row.key.as_ref(), &self.nav.activity),
                row.choice.id.name().to_lowercase(),
                row.key.clone(),
            )
        });
        self.nav.rows = rows;
        self.refresh_palette();
    }

    pub(crate) fn vm_key(&self, remote: &str, vm: &VmId) -> Option<Key> {
        Some(Key::Incus {
            remote: remote.to_owned(),
            endpoint: self.endpoint(remote)?,
            project: vm.project.to_string(),
            name: vm.name.to_string(),
        })
    }

    pub(crate) fn nav_key(&self, id: &Resource) -> Option<Key> {
        match id {
            Resource::Incus { remote, vm } => self.vm_key(remote, vm),
            Resource::Rdp(p) => Some(Key::Rdp(p.id)),
            Resource::Vnc(p) => Some(Key::Vnc { vnc: p.id }),
        }
    }

    // RDP and VNC have separate identity spaces even if a UUID is reused.
    pub(crate) fn profile_changed(
        &mut self,
        key: Key,
        added: bool,
        forget: bool,
        cx: &mut Context<Self>,
    ) {
        let source = match &key {
            Key::Rdp(_) => Source::Rdp,
            Key::Vnc { .. } => Source::Vnc,
            Key::Incus { .. } => return,
        };
        self.nav.activity.retain_profiles(&self.rdp.items);
        self.nav.activity.retain_vnc(&self.vnc.items);
        if added {
            if self.nav.source != Source::All {
                self.nav.source = source;
            }
            self.filter.clear();
        }
        if forget {
            self.nav.activity.forget(&key);
            self.record_activity(Change::Forget(key), cx);
        }
        self.rank_sidebar();
    }

    // SPICE and VNC share the frame receiver. Only the first frame from
    // the exact saved endpoint qualifies for recent connections.
    pub(crate) fn record_console_frame(&mut self, id: Resource, cx: &mut Context<Self>) {
        let change = match id {
            Resource::Vnc(p) if self.vnc.items.iter().any(|saved| saved.same_target(&p)) => {
                Change::VncConnected(p)
            }
            Resource::Incus { remote, vm } => {
                let Some(key) = self.vm_key(&remote, &vm) else {
                    return;
                };
                Change::Console(key)
            }
            _ => return,
        };
        self.record_activity(change, cx);
    }

    pub(crate) fn load_navigation(&mut self) {
        self.nav.config = profiles::config_path("rdp.json");
        if let Some(path) = self.nav.config.as_deref() {
            match Activity::load(path, &self.rdp.items) {
                Ok(mut activity) => {
                    activity.retain_vnc(&self.vnc.items);
                    self.nav.activity = activity;
                }
                Err(e) => self.report_error(e),
            }
        }
        self.rank_sidebar();
    }

    pub(crate) fn record_activity(&mut self, change: Change, cx: &mut Context<Self>) {
        let Some(path) = self
            .nav
            .config
            .clone()
            .or_else(|| self.rdp.profiles_path().map(ToOwned::to_owned))
            .or_else(|| {
                self.vnc
                    .profiles_path()
                    .map(|p| p.with_file_name("rdp.json"))
            })
        else {
            self.report_error("找不到配置目录，无法保存收藏和使用记录");
            cx.notify();
            return;
        };
        let visit = change.is_visit();
        let previous = self.nav.write.take();
        self.nav.write = Some(cx.spawn(async move |this, cx| {
            if let Some(previous) = previous {
                previous.await;
            }
            let result = cx
                .background_executor()
                .spawn(async move { Activity::update(&path, change) })
                .await;
            this.update(cx, |s, cx| {
                match result {
                    Ok(mut activity) => {
                        activity.retain_profiles(&s.rdp.items);
                        activity.retain_vnc(&s.vnc.items);
                        s.nav.activity = activity;
                        if visit {
                            s.refresh_palette();
                        } else {
                            s.rank_sidebar();
                        }
                    }
                    Err(e) => s.report_error(format!("收藏与使用记录未更新 · {e}")),
                }
                cx.notify();
            })
            .ok();
        }));
    }
}
