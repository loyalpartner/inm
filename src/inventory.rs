//! In all-remotes mode one server keeps its event subscription. The remaining
//! servers are polled concurrently. A row always carries its own server name.
use crate::{Remote, Resource, Vm, VmId, Workspace, incus, incus_remote, session};
use futures::{StreamExt, stream};
use gpui::{Context, SharedString, Window};
use std::{collections::BTreeMap, sync::Arc};

pub(super) struct Group {
    pub remote: SharedString,
    pub project: SharedString,
    pub vms: Vec<(Vm, Option<crate::navigation::Key>)>,
}

type Snapshot = Result<(Arc<Remote>, Vec<Vm>), String>;

#[derive(Default)]
pub(super) struct Inventory {
    pub all: bool,
    pub others: BTreeMap<SharedString, Snapshot>,
    generation: u64,
    worker: Option<tokio::task::AbortHandle>,
}

impl Inventory {
    fn invalidate(&mut self) {
        self.generation += 1;
        if let Some(task) = self.worker.take() {
            task.abort();
        }
    }
}

impl Drop for Inventory {
    fn drop(&mut self) {
        self.invalidate();
    }
}

impl Workspace {
    pub(crate) fn configured_remote(&self, name: &str) -> Result<Arc<Remote>, String> {
        self.incus
            .remotes
            .iter()
            .find(|r| r.name == name)
            .ok_or_else(|| "远端已移除，请刷新远端管理".to_string())
            .and_then(incus_remote::resolve_entry)
    }

    /// Reconcile changes made by the CLI as well as by the manager. The same
    /// name at a new address must not inherit live tabs or a cached inventory.
    pub(crate) fn replace_remotes(
        &mut self,
        entries: Vec<incus_remote::Entry>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.incus.current_remote.clone();
        let old = std::mem::replace(&mut self.incus.remotes, entries);
        let mut reload = false;
        for entry in &old {
            let unchanged = self
                .incus
                .remotes
                .iter()
                .any(|r| r.name == entry.name && r.address == entry.address);
            if !unchanged {
                self.rekey_remote(&entry.name, None);
                reload |= entry.name == current.as_ref();
            }
        }
        if reload
            || (self.incus.remote.is_err()
                && self
                    .incus
                    .remotes
                    .iter()
                    .any(|r| r.name == current.as_ref()))
        {
            let target = self.configured_remote(&current);
            self.activate_remote(current, target, w, cx);
        }
        if old != self.incus.remotes || reload {
            self.show_inventory(self.inventory.all, cx);
        }
    }

    pub(super) fn finish_vm_action(
        &mut self,
        target: (SharedString, VmId),
        epoch: u64,
        result: Result<(), String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.incus.changing.remove(&target);
        let (remote, id) = target;
        if let Err(msg) = result {
            self.report_error(format!("{remote}/{}/{}：{msg}", id.project, id.name));
        }
        if self.incus.remote_epoch == epoch || self.incus.current_remote == remote {
            self.refresh(w, cx);
        } else if self.inventory.all {
            self.refresh_others(cx);
        }
        cx.notify();
    }

    pub(crate) fn show_inventory(&mut self, all: bool, cx: &mut Context<Self>) {
        if !all {
            self.inventory.invalidate();
        }
        self.inventory.all = all;
        self.inventory.others.clear();
        self.regroup();
        self.refresh_others(cx);
        cx.notify();
    }

    pub(crate) fn refresh_inventory(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.refresh(w, cx);
        self.refresh_others(cx);
    }

    fn refresh_others(&mut self, cx: &mut Context<Self>) {
        if !self.inventory.all {
            return;
        }
        self.inventory.invalidate();
        let generation = self.inventory.generation;
        let entries: Vec<_> = self
            .incus
            .remotes
            .iter()
            .filter(|r| r.name != self.incus.current_remote.as_ref())
            .cloned()
            .collect();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let task = session::runtime().spawn(async move {
            let mut requests = stream::iter(entries)
                .map(|entry| async move {
                    let result = async {
                        let remote = incus_remote::resolve_entry(&entry)?;
                        let vms = incus::list_vms(&remote).await?;
                        Ok((remote, vms))
                    }
                    .await;
                    (SharedString::from(entry.name), result)
                })
                .buffer_unordered(4);
            while let Some(result) = requests.next().await {
                if tx.send(result).await.is_err() {
                    break;
                }
            }
        });
        self.inventory.worker = Some(task.abort_handle());
        cx.spawn(async move |this, cx| {
            while let Some((name, result)) = rx.recv().await {
                if this
                    .update(cx, |s, cx| {
                        if s.accept_inventory(generation, name, result) {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn accept_inventory(&mut self, generation: u64, name: SharedString, result: Snapshot) -> bool {
        if !self.inventory.all
            || generation != self.inventory.generation
            || name == self.incus.current_remote
            || !self.incus.remotes.iter().any(|r| r.name == name.as_ref())
        {
            return false;
        }
        self.inventory.others.insert(name, result);
        self.regroup();
        true
    }

    fn servers(&self) -> Vec<(&SharedString, &[Vm])> {
        let mut servers = vec![(&self.incus.current_remote, self.incus.vms.as_slice())];
        if self.inventory.all {
            servers.extend(self.inventory.others.iter().filter_map(|(name, result)| {
                result.as_ref().ok().map(|(_, vms)| (name, vms.as_slice()))
            }));
            servers.sort_by_key(|(name, _)| *name);
        }
        servers
    }

    pub(crate) fn matching_vms<'a>(
        &'a self,
        needle: &'a str,
    ) -> impl Iterator<Item = (&'a SharedString, &'a Vm)> {
        self.servers().into_iter().flat_map(move |(name, vms)| {
            let all = needle.is_empty()
                || "incus".contains(needle)
                || name.to_lowercase().contains(needle);
            vms.iter()
                .filter(move |vm| {
                    all || vm.id.name.to_lowercase().contains(needle)
                        || vm.id.project.to_lowercase().contains(needle)
                })
                .map(move |vm| (name, vm))
        })
    }

    pub(super) fn regroup(&mut self) {
        let needle = self.filter.to_lowercase();
        let mut groups: Vec<Group> = vec![];
        for (remote, vm) in self.matching_vms(&needle) {
            let key = self.vm_key(remote, &vm.id);
            if !self.nav.visible(key.as_ref()) {
                continue;
            }
            let row = (vm.clone(), key);
            match groups.last_mut() {
                Some(g) if &g.remote == remote && g.project == vm.id.project => g.vms.push(row),
                _ => groups.push(Group {
                    remote: remote.clone(),
                    project: vm.id.project.clone(),
                    vms: vec![row],
                }),
            }
        }
        self.incus.grouped = groups;
        if self.overlay.palette().is_some_and(|p| p.selected.is_none()) {
            self.select_first_match();
        }
    }

    // Reuse the exact connection configuration that supplied this VM. Promote
    // its snapshot so the normal details, rename and power paths stay scoped.
    pub(crate) fn select_vm_source(
        &mut self,
        name: &SharedString,
        id: &VmId,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if name == &self.incus.current_remote {
            return self.incus.vms.iter().any(|v| &v.id == id);
        }
        if !self.inventory.all
            || !self
                .inventory
                .others
                .get(name)
                .and_then(|s| s.as_ref().ok())
                .is_some_and(|(_, vms)| vms.iter().any(|v| &v.id == id))
        {
            return false;
        }
        let Some(Ok((remote, vms))) = self.inventory.others.remove(name) else {
            return false;
        };
        let previous = self
            .incus
            .remote
            .clone()
            .map(|r| (r, std::mem::take(&mut self.incus.vms)));
        if self
            .incus
            .remotes
            .iter()
            .any(|e| e.name == self.incus.current_remote.as_ref())
        {
            self.inventory
                .others
                .insert(self.incus.current_remote.clone(), previous);
        }
        self.activate_remote(name.clone(), Ok(remote), w, cx);
        self.set_vms(vms);
        self.refresh_others(cx);
        true
    }

    pub(crate) fn open_vm_row(
        &mut self,
        resource: &Resource,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Resource::Incus { remote, vm } = resource
            && self.select_vm_source(remote, vm, w, cx)
            && self.incus.vms.iter().any(|v| v.id == *vm && v.running())
        {
            self.open_or_focus(vm.clone(), w, cx);
        } else {
            self.report_error("该虚拟机未运行或远端已改变");
            cx.notify();
        }
    }
}

#[gpui::test]
fn stale_results_cannot_replace_the_selected_server(cx: &mut gpui::TestAppContext) {
    let (view, cx) = cx.add_window_view(crate::tests::manager);
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            let name: SharedString = "inm-test-unconfigured".into();
            s.inventory.all = true;
            s.incus.remotes.push(incus_remote::Entry {
                name: name.to_string(),
                address: "unix:///not-present".into(),
                default: false,
            });
            let remote = Arc::new(Remote::Local("/nonexistent-inm-socket".into()));
            let mut secondary = s.incus.vms.clone();
            secondary[0].state = incus::Status::Running;
            let id = secondary[0].id.clone();
            assert!(s.accept_inventory(0, name.clone(), Ok((remote.clone(), secondary))));
            s.inventory.invalidate();
            assert!(!s.accept_inventory(0, name.clone(), Err("stale".into())));
            assert!(!s.accept_inventory(1, "removed".into(), Err("removed".into())));
            assert!(s.select_vm_source(&name, &id, w, cx));
            assert!(Arc::ptr_eq(
                s.incus.remote.as_ref().unwrap_or_else(|_| panic!()),
                &remote
            ));
            assert!(s.incus.vms[0].running());
            assert!(!s.accept_inventory(s.inventory.generation, name, Err("late".into())));
            s.show_inventory(false, cx);
        })
    });
}
