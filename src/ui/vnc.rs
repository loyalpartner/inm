use super::direct::{DialogMode, DirectDialog, Protocol};
use crate::{
    Overlay, Resource, Workspace, navigation::Key, profiles::Action, vnc::Profile, vnc_session,
};
use gpui::{Context, Window};
use std::sync::Arc;

impl Workspace {
    pub(super) fn vnc_tab(&self, id: uuid::Uuid) -> Option<&crate::ConsoleTab> {
        self.tabs
            .iter()
            .find(|t| matches!(&t.id, Resource::Vnc(p) if p.id == id))
    }

    pub(crate) fn open_vnc_profile(&mut self, p: &Profile, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.vnc_tab(p.id) {
            let live = tab.disconnected.is_none();
            self.focus_tab(&tab.id.clone(), w, cx);
            if live {
                return;
            }
        }
        self.open_vnc(Some(p), w, cx);
    }

    pub(crate) fn open_vnc(
        &mut self,
        profile: Option<&Profile>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.release_input();
        let mut form = DirectDialog::new(Protocol::Vnc);
        if let Some(p) = profile {
            form.id = self
                .vnc
                .items
                .iter()
                .find(|item| item.id == p.id)
                .map(|p| p.id);
            form.set_target(self.vnc_tab(p.id), &p.address, &p.name, &p.group);
        }
        self.overlay = Overlay::Direct(Box::new(form));
        w.focus(&self.remote_focus);
        cx.notify();
    }

    pub(super) fn submit_vnc(&mut self, action: Action, w: &mut Window, cx: &mut Context<Self>) {
        let Overlay::Direct(form) = &mut self.overlay else {
            return;
        };
        let mut profile = if action == Action::Delete {
            let Some(p) = self.vnc.items.iter().find(|item| Some(item.id) == form.id) else {
                return;
            };
            p.clone()
        } else {
            match Profile::new(form.id, &form.address, &form.name, &form.group) {
                Ok(p) => p,
                Err(e) => {
                    form.error = Some(e);
                    return;
                }
            }
        };
        if action.connects() && form.password.len() > 8 {
            form.error = Some("传统 VNC 密码最多 8 字节".into());
            form.focus_password();
            return;
        }
        if action == Action::Connect {
            // An edited, unsaved connection must not claim the original
            // profile's sidebar entry, workspace slot or retry address.
            if form.id.is_some() && !self.vnc.items.contains(&profile) {
                profile.id = uuid::Uuid::new_v4();
            }
            return self.start_vnc(profile, w, cx);
        }

        let token = form.begin_request();
        let mut provider = self.vnc.clone();
        let task = cx.background_executor().spawn(async move {
            provider.update(profile.clone(), action == Action::Delete)?;
            Ok::<_, String>((provider, profile))
        });
        cx.spawn_in(w, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |s, w, cx| {
                let Some(form) = s.finish_direct_request(token) else {
                    return;
                };
                cx.notify();
                let (provider, profile) = match result {
                    Ok(data) => data,
                    Err(e) => {
                        form.error = Some(e);
                        return;
                    }
                };
                let previous = s.vnc.items.iter().find(|p| p.id == profile.id);
                let added = previous.is_none() && action != Action::Delete;
                let forget = action == Action::Delete
                    || previous.is_some_and(|p| p.address != profile.address);
                s.vnc = provider;
                s.profile_changed(
                    Key::Vnc { vnc: profile.id },
                    &profile.group,
                    added,
                    forget,
                    cx,
                );
                if action == Action::SaveConnect {
                    return s.start_vnc(profile, w, cx);
                }
                s.dismiss_overlay(w);
                if let Some(tab) = s.vnc_tab(profile.id).filter(|t| t.restored) {
                    if action == Action::Delete {
                        s.close_tab(&tab.id.clone());
                    } else {
                        s.restore_tab(Resource::Vnc(Arc::new(profile)), Some(tab.serial));
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    fn start_vnc(&mut self, profile: Profile, window: &mut Window, cx: &mut Context<Self>) {
        let Overlay::Direct(form) = &mut self.overlay else {
            return;
        };
        let password = std::mem::take(&mut form.password);
        let mode = form.mode;
        self.dismiss_overlay(window);
        let retry = match mode {
            DialogMode::Retry(old)
                if self
                    .tabs
                    .iter()
                    .any(|t| t.serial == old && t.disconnected.is_some()) =>
            {
                Some(old)
            }
            DialogMode::Connect if self.vnc_tab(profile.id).is_none() => None,
            _ => return,
        };
        let (handle, frames) = vnc_session::connect(profile.address.clone(), password);
        self.next_session += 1;
        let serial = self.next_session;
        self.wanted = Some(serial);
        self.attach_or_replace_console(serial, Resource::Vnc(Arc::new(profile)), handle, retry);
        self.log_session(serial, "开始连接");
        self.watch_frames(serial, frames, cx);
    }
}

#[cfg(test)]
#[gpui::test]
fn vnc_unsaved_address_change_retries_the_temporary_target(cx: &mut gpui::TestAppContext) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let temporary = listener.local_addr().unwrap().to_string();
    let saved = Profile::new(None, "original", "desk", "lab").unwrap();
    let (view, cx) = cx.add_window_view(crate::tests::manager);
    cx.update(|w, app| {
        app.write_to_clipboard(gpui::ClipboardItem::new_string(temporary.clone()));
        view.update(app, |s, cx| {
            s.vnc.items.push(saved.clone());
            s.open_vnc_profile(&saved, w, cx);
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("shift-tab cmd-v enter enter");
    cx.update(|_, app| {
        view.update(app, |s, cx| {
            let tab = s.active_tab().unwrap();
            let Resource::Vnc(p) = &tab.id else { panic!() };
            assert_eq!(p.address, temporary);
            assert_ne!(p.id, saved.id);
            assert!(s.vnc.items == std::slice::from_ref(&saved));
            assert!(s.end_session(tab.serial));
            cx.notify();
        });
    });
    cx.run_until_parked();
    let retry = cx.debug_bounds("vnc-retry").unwrap().center();
    cx.simulate_click(retry, Default::default());
    cx.update(|_, app| {
        let Overlay::Direct(form) = &view.read(app).overlay else {
            panic!()
        };
        assert_eq!(form.address, temporary);
        assert!(form.id.is_none());
    });
    cx.simulate_keystrokes("enter");
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            assert_eq!(s.tabs.len(), 1);
            assert!(matches!(&s.tabs[0].id, Resource::Vnc(p) if p.address == temporary));
            s.open_vnc_profile(&saved, w, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|_, app| {
        let Overlay::Direct(form) = &view.read(app).overlay else {
            panic!()
        };
        assert_eq!(form.id, Some(saved.id));
        assert_eq!(form.address, saved.address);
    });
}
