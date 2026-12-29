use super::remotes::button;
use crate::rdp::{Activity, Change};
use crate::rdp_credentials::{Action, Request};
use crate::{Overlay, Resource, Workspace, rdp::Profile, rdp_session, theme};
use gpui::{
    AppContext, Context, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px, relative,
};
use std::sync::Arc;
use zeroize::{Zeroize, Zeroizing};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum RdpSection {
    #[default]
    All,
    Favorites,
    Recent,
}

struct ProfileTip(SharedString);

impl gpui::Render for ProfileTip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_2()
            .max_w(px(440.))
            .rounded_md()
            .shadow_lg()
            .border_1()
            .border_color(theme::border())
            .bg(theme::panel())
            .text_xs()
            .text_color(theme::text())
            .child(self.0.clone())
    }
}

// Freeze the action while the user types. A disconnect must not change
// Enter from saving an edit to launching a new connection.
#[derive(Clone, Copy, Default, PartialEq)]
enum DialogMode {
    #[default]
    Connect,
    Edit,
    Retry(u64),
}

#[derive(Default)]
pub(crate) struct RdpDialog {
    id: Option<uuid::Uuid>,
    // Temporary connections have no saved ID. Track the failed session
    // separately so cancelling a retry never destroys the only snapshot.
    mode: DialogMode,
    address: String,
    guest: Option<GuestAddresses>,
    username: String,
    password: Zeroizing<String>,
    name: String,
    group: String,
    field: usize,
    error: Option<String>,
    deleting: bool,
    remember: bool,
    audio: bool,
    dual_monitor: bool,
    busy: bool,
}

struct GuestAddresses {
    token: uuid::Uuid,
    choices: Vec<(String, String)>,
    hint: &'static str,
    edited: bool,
}

impl RdpDialog {
    fn apply_addresses(
        &mut self,
        token: uuid::Uuid,
        result: Result<Vec<(String, String)>, String>,
    ) {
        let Some(guest) = self.guest.as_mut().filter(|g| g.token == token) else {
            return;
        };
        if self.busy {
            return;
        }
        let Ok(choices) = result else {
            guest.hint = "无法读取来宾网络，请手动填写本机可达的地址";
            return;
        };
        guest.hint = match choices.as_slice() {
            [] => "未发现可用地址，请手动填写",
            [(_, ip)] if !guest.edited && self.address.is_empty() && self.password.is_empty() => {
                self.address = ip.clone();
                if self.field == 0 {
                    self.field = 1;
                }
                "已填入来宾地址，可手动修改。请确认本机能直接访问该地址"
            }
            _ => "选择本机可达的网卡地址，或手动填写",
        };
        guest.choices = choices;
    }

    fn select_address(&mut self, token: uuid::Uuid, index: usize) {
        if self.busy {
            return;
        }
        let Some((_, ip)) = self
            .guest
            .as_ref()
            .filter(|g| g.token == token)
            .and_then(|g| g.choices.get(index))
        else {
            return;
        };
        if *ip != self.address {
            self.address = ip.clone();
            self.clear_login();
        }
        self.error = None;
        self.field = 1;
    }

    fn clear_login(&mut self) {
        self.password.zeroize();
        self.remember = false;
    }

    fn field_mut(&mut self) -> &mut String {
        match self.field {
            0 => &mut self.address,
            1 => &mut self.username,
            2 => &mut self.password,
            3 => &mut self.name,
            _ => &mut self.group,
        }
    }
    fn profile(&self) -> Result<Profile, String> {
        let mut profile = Profile::new(
            self.id,
            &self.address,
            &self.username,
            &self.name,
            &self.group,
        )?;
        profile.audio = self.audio;
        profile.dual_monitor = self.dual_monitor;
        Ok(profile)
    }
}

impl Workspace {
    fn profile_tab(&self, id: uuid::Uuid) -> Option<&crate::ConsoleTab> {
        self.tabs
            .iter()
            .find(|t| matches!(&t.id,Resource::Rdp(p) if p.id==id))
    }

    pub(crate) fn open_profile(
        &mut self,
        profile: &Profile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.profile_tab(profile.id) {
            let live = tab.disconnected.is_none();
            self.focus_tab(&tab.id.clone(), window, cx);
            if live {
                return;
            }
        }
        self.open_rdp(Some(profile), None, window, cx)
    }

    pub(super) fn open_vm_rdp(
        &mut self,
        id: crate::VmId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.incus.vms.iter().any(|v| v.id == id && v.running()) {
            return;
        }
        self.open_rdp(None, None, window, cx);
        let Overlay::Rdp(form) = &mut self.overlay else {
            return;
        };
        form.name = id.name.to_string();
        form.group = format!("{}/{}", self.incus.current_remote, id.project);
        let token = uuid::Uuid::new_v4();
        form.guest = Some(GuestAddresses {
            token,
            choices: vec![],
            hint: "正在读取来宾网卡… 也可直接输入地址",
            edited: false,
        });
        let remote = self.incus.remote.clone();
        cx.spawn(async move |this, cx| {
            let result = crate::session::runtime()
                .spawn(async move { crate::incus::rdp_addresses(remote?.as_ref(), &id).await })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update(cx, |s, cx| {
                if let Overlay::Rdp(form) = &mut s.overlay {
                    form.apply_addresses(token, result);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn open_rdp(
        &mut self,
        profile: Option<&Profile>,
        error: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.release_input();
        let mut form = RdpDialog {
            error,
            ..Default::default()
        };
        if let Some(p) = profile {
            form.id = self
                .rdp
                .items
                .iter()
                .any(|item| item.id == p.id)
                .then_some(p.id);
            form.remember =
                cfg!(target_os = "macos") && form.id.is_some() && p.credential.is_some();
            form.address = p.address.clone();
            form.username = p.username.clone();
            form.name = p.name.clone();
            form.group = p.group.clone();
            form.audio = p.audio;
            form.dual_monitor = p.dual_monitor;
            form.mode = match self.profile_tab(p.id) {
                Some(tab) if tab.disconnected.is_some() => DialogMode::Retry(tab.serial),
                Some(_) => DialogMode::Edit,
                None => DialogMode::Connect,
            };
            form.field = if form.mode == DialogMode::Edit { 0 } else { 2 };
        }
        self.overlay = Overlay::Rdp(Box::new(form));
        window.focus(&self.remote_focus);
        cx.notify();
    }

    fn submit_rdp(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let Overlay::Rdp(form) = &mut self.overlay else {
            return;
        };
        cx.notify();
        if form.busy {
            return;
        }
        let profile = if action == Action::Delete {
            let Some(p) = self.rdp.items.iter().find(|item| Some(item.id) == form.id) else {
                return;
            };
            p.clone()
        } else {
            match form.profile() {
                Ok(p) => p,
                Err(e) => {
                    form.error = Some(e);
                    return;
                }
            }
        };
        if action == Action::Delete && !form.deleting {
            form.deleting = true;
            return;
        }
        if action.connects() && form.password.is_empty() && !form.remember {
            form.field = 2;
            form.error = Some("请输入 Windows 登录密码".into());
            return;
        }
        form.busy = true;
        form.error = None;
        let request = Request {
            action,
            profile,
            remember: form.remember,
            password: std::mem::take(&mut form.password),
        };
        let mut provider = self.rdp.clone();
        // The macOS keychain may prompt for access. Keep the UI responsive.
        let task = cx.background_executor().spawn(async move {
            let prepared = request.run(&mut provider)?;
            Ok::<_, String>((prepared, provider))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |s, w, cx| {
                let Overlay::Rdp(form) = &mut s.overlay else {
                    return;
                };
                form.busy = false;
                cx.notify();
                let (prepared, provider) = match result {
                    Ok(data) => data,
                    Err(error) => {
                        form.field = 2;
                        form.error = Some(error);
                        return;
                    }
                };
                let id = prepared.profile.id;
                let saved = matches!(action, Action::Save | Action::SaveConnect);
                let previous = s.rdp.items.iter().find(|p| p.id == id);
                let added = saved && previous.is_none();
                let forget = action == Action::Delete
                    || (saved && previous.is_some_and(|p| !p.same_target(&prepared.profile)));
                // The keychain task cloned the profile list before awaiting the
                // system prompt. Keep any activity recorded while it was open.
                s.rdp.items = provider.items;
                s.rdp.collapsed = provider.collapsed;
                s.rdp.activity.retain_profiles(&s.rdp.items);
                if added || s.rdp.items.is_empty() {
                    s.rdp_section = RdpSection::All;
                }
                if forget {
                    s.rdp.activity.recent.retain(|v| *v != id);
                    s.record_activity(Change::Forget(id), cx);
                }
                if let Some(warning) = prepared.warning {
                    s.report_error(warning)
                }
                if action.connects() {
                    s.start_rdp(prepared.profile, prepared.password, w, cx);
                } else {
                    if let Some(tab) = s.profile_tab(id).filter(|t| t.restored) {
                        if action == Action::Delete {
                            s.close_tab(&tab.id.clone());
                        } else {
                            s.restore_tab(
                                Resource::Rdp(Arc::new(prepared.profile)),
                                Some(tab.serial),
                            );
                        }
                    }
                    s.dismiss_overlay(w);
                }
            })
            .ok();
        })
        .detach();
    }

    fn start_rdp(
        &mut self,
        profile: Profile,
        password: Zeroizing<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Overlay::Rdp(form) = &self.overlay else {
            return;
        };
        let retry = match form.mode {
            DialogMode::Retry(serial) => Some(serial),
            DialogMode::Connect => None,
            DialogMode::Edit => return,
        };
        if let Some(tab) = self.profile_tab(profile.id)
            && Some(tab.serial) != retry
        {
            let id = tab.id.clone();
            self.dismiss_overlay(window);
            self.focus_tab(&id, window, cx);
            return;
        }
        if let Some(serial) = retry
            && !self
                .tabs
                .iter()
                .any(|tab| tab.serial == serial && tab.disconnected.is_some())
        {
            self.dismiss_overlay(window);
            return;
        }
        let initial = self
            .console_layout
            .get()
            .and_then(|layout| rdp_session::desktop(layout.bounds.size))
            .unwrap_or((1280, 800));
        let connection = match rdp_session::connect(&profile, password, initial) {
            Ok(c) => c,
            Err(e) => {
                self.open_rdp(Some(&profile), Some(e), window, cx);
                if let Some(serial) = retry
                    && let Overlay::Rdp(form) = &mut self.overlay
                {
                    form.mode = DialogMode::Retry(serial);
                }
                return;
            }
        };
        self.next_session += 1;
        let serial = self.next_session;
        self.wanted = Some(serial);
        self.attach_or_replace_console(
            serial,
            Resource::Rdp(Arc::new(profile)),
            connection.handle,
            retry,
        );
        self.active_tab_mut().unwrap().rdp = Some(connection.control);
        self.log_session(serial, "开始连接");
        let mut notices = connection.notices;
        cx.spawn_in(window, async move |this, cx| {
            use futures::StreamExt;
            while let Some(notice) = notices.next().await {
                if !this
                    .update_in(cx, |s, w, cx| s.apply_rdp_event(serial, notice, w, cx))
                    .unwrap_or(false)
                {
                    return;
                }
            }
            this.update(cx, |s, cx| {
                if s.end_session(serial) {
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        self.dismiss_overlay(window);
    }

    pub(crate) fn apply_rdp_event(
        &mut self,
        serial: u64,
        event: rdp_session::EventNotice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use rdp_session::EventNotice;
        let Some(index) = self
            .tabs
            .iter()
            .position(|t| t.serial == serial && t.disconnected.is_none() && t.rdp.is_some())
        else {
            return false;
        };
        let active = self.active_tab().is_some_and(|t| t.serial == serial);
        let reset = match &event {
            EventNotice::Certificate(_) | EventNotice::ResizeFallback => true,
            EventNotice::Reconnecting(_) => self.tabs[index].reconnecting.is_none(),
            EventNotice::DualMonitor(_)
            | EventNotice::Quality(_)
            | EventNotice::Frame(_)
            | EventNotice::Wake => false,
        };
        let message = match &event {
            EventNotice::Certificate(_) => Some("等待确认证书"),
            EventNotice::ResizeFallback => Some("回退到固定分辨率"),
            EventNotice::Wake => Some("本机已唤醒"),
            EventNotice::Reconnecting(_) if reset => Some("连接中断，正在重连"),
            EventNotice::Frame(_) if self.tabs[index].reconnecting.is_some() => Some("连接已恢复"),
            EventNotice::Frame(_) if !self.tabs[index].received_frame => Some("已收到首帧"),
            EventNotice::DualMonitor(true) if self.tabs[index].dual_requested() => {
                Some("服务器确认双屏")
            }
            EventNotice::DualMonitor(false) if self.tabs[index].dual_requested() => {
                Some("已回退到完整桌面")
            }
            _ => None,
        };
        if let Some(text) = message {
            self.log_session(serial, text);
        }
        // Cookie reconnects can omit the layout. Keep the last confirmation
        // only while the desktop dimensions are still compatible with it.
        let lost_layout = self.tabs[index].dual_confirmed
            && match &event {
                EventNotice::DualMonitor(false) => true,
                EventNotice::Frame(frame) => !crate::ConsoleTab::fits_dual_frame(frame),
                _ => false,
            };
        if reset || lost_layout || matches!(event, EventNotice::Wake) {
            if active {
                self.release_input();
            }
            let tab = &mut self.tabs[index];
            tab.scroll_remainder = 0.;
            tab.horizontal_remainder = 0.;
        }
        if reset || lost_layout {
            let tab = &mut self.tabs[index];
            tab.monitor = Default::default();
            if !matches!(event, EventNotice::Reconnecting(_)) {
                tab.dual_confirmed = false;
            }
        }
        if reset {
            self.tabs[index].quality = Default::default();
            if let Some(frame) = self.tabs[index].frame.take() {
                self.retire_frame(frame);
            }
        }
        let tab = &mut self.tabs[index];
        match event {
            EventNotice::DualMonitor(confirmed) => {
                // A first frame can arrive before the layout notification.
                tab.dual_confirmed = confirmed && tab.dual_requested();
                if !confirmed && active && tab.dual_requested() {
                    self.report_notice(
                        "服务器未确认双屏布局，已显示完整桌面",
                        crate::NOTICE_LIFETIME,
                        window,
                        cx,
                    );
                }
            }
            EventNotice::Quality(quality) => {
                tab.quality = quality;
                if !active {
                    return true;
                }
            }
            EventNotice::Frame(frame) => {
                let restored = std::mem::take(&mut tab.reconnecting);
                let first = !std::mem::replace(&mut tab.received_frame, true);
                let visit = match &tab.id {
                    Resource::Rdp(p)
                        if first && self.rdp.items.iter().any(|saved| saved.same_target(p)) =>
                    {
                        Some(p.clone())
                    }
                    _ => None,
                };
                if let Some(old) = tab.frame.replace(frame) {
                    self.retire_frame(old);
                }
                if let Some(profile) = visit {
                    self.record_activity(Change::Connected(profile), cx);
                }
                if restored.is_some() && active {
                    self.report_notice("远程桌面已恢复", crate::NOTICE_LIFETIME, window, cx);
                }
            }
            EventNotice::Reconnecting(seconds) => tab.reconnecting = Some(seconds),
            EventNotice::Wake => {
                if active {
                    self.held_modifiers = Default::default();
                }
            }
            EventNotice::Certificate(challenge) => tab.challenge = Some(challenge),
            EventNotice::ResizeFallback => {
                tab.fullscreen_size = None;
                tab.hidpi = false;
                if let Some(control) = &mut tab.rdp {
                    control.resize = None;
                }
                self.report_notice(
                    "服务器未完成动态调整，正在重连，本次将保持固定分辨率",
                    crate::NOTICE_LIFETIME,
                    window,
                    cx,
                );
            }
        }
        cx.notify();
        true
    }

    fn cancel_resume(&mut self, serial: u64, cx: &mut Context<Self>) {
        let Some(tab) = self
            .active_tab()
            .filter(|t| t.serial == serial && t.reconnecting.is_some())
        else {
            return;
        };
        *tab.handle.failure.lock().unwrap() = Some("已取消自动重连".into());
        tab.handle.send_input(crate::InputEvent::Shutdown);
        self.end_session(serial);
        cx.notify();
    }

    fn rdp_key(&mut self, key: &gpui::Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let Overlay::Rdp(form) = &mut self.overlay else {
            return;
        };
        cx.notify();
        if form.busy {
            return;
        }
        if key.key == "escape" {
            self.dismiss_overlay(window);
            return;
        }
        if form.deleting {
            return;
        }
        let shortcut = key.modifiers.platform || key.modifiers.control;
        form.error = None;
        let previous = (form.field < 2).then(|| form.field_mut().clone());
        match key.key.as_str() {
            "tab" => {
                let step = if key.modifiers.shift { 4 } else { 1 };
                form.field = (form.field + step) % 5;
                if form.mode == DialogMode::Edit && !cfg!(target_os = "macos") && form.field == 2 {
                    form.field = (form.field + step) % 5
                }
                return;
            }
            "enter" if form.mode == DialogMode::Edit => {
                return self.submit_rdp(Action::Save, window, cx);
            }
            "enter" if form.field < 2 => {
                form.field += 1;
                return;
            }
            "enter" => return self.submit_rdp(Action::Connect, window, cx),
            "backspace" if shortcut => form.field_mut().zeroize(),
            "backspace" => {
                form.field_mut().pop();
            }
            "v" if shortcut => {
                if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                    if text.len() > 4096 || text.chars().any(char::is_control) {
                        form.error = Some("请粘贴单行内容，最多 4096 字节".into());
                        return;
                    }
                    form.field_mut().zeroize();
                    *form.field_mut() = text;
                }
            }
            _ if !shortcut => {
                if let Some(text) = &key.key_char
                    && !text.chars().any(char::is_control)
                {
                    let field = form.field_mut();
                    if field.len() + text.len() <= 4096 {
                        field.push_str(text)
                    }
                }
            }
            _ => {}
        }
        // Navigation is not an edit, even if the VM lookup is still in flight.
        if let Some(previous) = previous
            && previous != *form.field_mut()
        {
            if form.field == 0
                && let Some(guest) = &mut form.guest
            {
                guest.edited = true;
            }
            if !form.password.is_empty() || form.id.is_some() {
                form.clear_login();
            }
        }
    }

    // Preserve click and connection order even if disk writes complete slowly.
    fn record_activity(&mut self, change: Change, cx: &mut Context<Self>) {
        let Some(path) = self.rdp.profiles_path().map(ToOwned::to_owned) else {
            return;
        };
        let previous = self.rdp_activity_write.take();
        self.rdp_activity_write = Some(cx.spawn(async move |this, cx| {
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
                        s.rdp.activity = activity;
                    }
                    Err(e) => s.report_error(format!("RDP 收藏与最近记录未更新 · {e}")),
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn clear_recent(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.release_input();
        cx.spawn_in(w, async move |this, cx| {
            let answer = cx.prompt(
                gpui::PromptLevel::Warning,
                "清空最近连接？",
                Some("已保存的配置、收藏和正在使用的会话都会保留。"),
                &["取消", "清空"],
            );
            if matches!(answer.await, Ok(1)) {
                this.update(cx, |s, cx| s.record_activity(Change::ClearRecent, cx))
                    .ok();
            }
        })
        .detach();
    }

    fn rdp_sections(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .pb_1()
            .flex_shrink_0()
            .children(
                [
                    ("rdp-all", "全部", RdpSection::All),
                    ("rdp-favorites", "收藏", RdpSection::Favorites),
                    ("rdp-recent", "最近", RdpSection::Recent),
                ]
                .into_iter()
                .map(|(id, name, section)| {
                    button(id, name, false)
                        .text_color(theme::dim())
                        .when(self.rdp_section == section, |el| {
                            el.bg(theme::selected()).text_color(theme::text())
                        })
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.rdp_section = section;
                            cx.notify();
                        }))
                }),
            )
            .child(div().flex_1())
            .when(
                self.rdp_section == RdpSection::Recent
                    && !self.rdp.activity.recent.is_empty()
                    && self.filter.is_empty(),
                |el| {
                    el.child(
                        button("rdp-clear-recent", "清空", false)
                            .on_click(cx.listener(|s, _, w, cx| s.clear_recent(w, cx))),
                    )
                },
            )
    }

    pub(crate) fn visible_profiles(&self, needle: &str) -> Vec<&Profile> {
        let mut profiles: Vec<_> = self
            .rdp
            .items
            .iter()
            .filter(|p| {
                p.matches(needle)
                    && match self.rdp_section {
                        RdpSection::All => true,
                        RdpSection::Favorites => self.rdp.activity.favorites.contains(&p.id),
                        RdpSection::Recent => self.rdp.activity.recent.contains(&p.id),
                    }
            })
            .collect();
        if self.rdp_section == RdpSection::Recent {
            profiles.sort_by_key(|p| self.rdp.activity.recent_index(p.id));
        }
        profiles
    }

    pub(super) fn render_rdp_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let needle = self.filter.to_lowercase();
        let mut last = None;
        let mut rows = div()
            .id("rdp-profiles")
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .min_h_0();
        let profiles = self.visible_profiles(&needle);
        if profiles.is_empty() && !self.rdp.items.is_empty() {
            let hint = match self.rdp_section {
                _ if !needle.is_empty() => "没有匹配的连接",
                RdpSection::Favorites => "点击连接旁的 ☆ 添加收藏",
                _ => "连接已保存的桌面后会显示在这里",
            };
            rows = rows.child(
                div()
                    .px_3()
                    .py_2()
                    .text_xs()
                    .text_color(theme::dim())
                    .child(hint),
            );
        }
        for p in profiles {
            let grouped = self.rdp_section == RdpSection::All;
            let collapsed = grouped && needle.is_empty() && self.rdp.collapsed.contains(&p.group);
            if grouped && last != Some(&p.group) && !p.group.is_empty() {
                let group = p.group.clone();
                rows = rows.child(
                    div()
                        .id(SharedString::from(format!("rdp-group-{group}")))
                        .px_3()
                        .py_1()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(theme::dim())
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::hover()))
                        .child(format!("{}  {group}", if collapsed { "▸" } else { "▾" }))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if !s.rdp.collapsed.remove(&group) {
                                s.rdp.collapsed.insert(group.clone());
                            }
                            cx.notify()
                        })),
                );
            }
            last = Some(&p.group);
            if collapsed {
                continue;
            }
            let id = p.id;
            let detail: SharedString =
                format!("{}\n{} @ {}", p.title(), p.username, p.address).into();
            let favorite = self.rdp.activity.favorites.contains(&id);
            let profile = p.clone();
            let edit = profile.clone();
            let tab = self.profile_tab(p.id);
            let active = tab.is_some_and(|tab| self.active.as_ref() == Some(&tab.id));
            rows = rows.child(
                div()
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .pl_3()
                    .pr_1()
                    .py_1()
                    .when(active, |el| el.bg(theme::selected()))
                    .child(
                        div()
                            .id(SharedString::from(format!("rdp-{}", p.id)))
                            .tooltip(move |_, cx| cx.new(|_| ProfileTip(detail.clone())).into())
                            .flex_1()
                            .pr_1()
                            .min_w_0()
                            .cursor_pointer()
                            .text_sm()
                            .text_color(theme::text())
                            .hover(|s| s.text_color(theme::accent()))
                            .child(div().truncate().whitespace_normal().line_clamp(1).child(
                                format!(
                                    "{}{}",
                                    match tab {
                                        Some(t) if t.disconnected.is_some() => "○  ",
                                        Some(t) if t.reconnecting.is_some() => "↻  ",
                                        Some(_) => "●  ",
                                        None => "",
                                    },
                                    p.title()
                                ),
                            ))
                            .child(
                                div()
                                    .text_xs()
                                    .truncate()
                                    .whitespace_normal()
                                    .line_clamp(1)
                                    .text_color(theme::dim())
                                    .child(format!("{} @ {}", p.username, p.address)),
                            )
                            .on_click(
                                cx.listener(move |s, _, w, cx| s.open_profile(&profile, w, cx)),
                            ),
                    )
                    .child(
                        button(
                            format!("favorite-{id}"),
                            if favorite { "★" } else { "☆" },
                            false,
                        )
                        .text_sm()
                        .px_1()
                        .text_color(if favorite {
                            gpui::rgb(0xe4b452)
                        } else {
                            theme::dim()
                        })
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.record_activity(Change::Favorite(id, !favorite), cx)
                        })),
                    )
                    .child(button(format!("edit-{}", p.id), "编辑", false).on_click(
                        cx.listener(move |s, _, w, cx| s.open_rdp(Some(&edit), None, w, cx)),
                    )),
            );
        }
        div()
            .flex()
            .flex_col()
            .max_h(relative(if self.incus.vms.len() <= 2 {
                0.65
            } else {
                0.45
            }))
            .flex_shrink_0()
            .border_t_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_shrink_0()
                    .pl_3()
                    .pr_1()
                    .py_2()
                    .text_xs()
                    .text_color(theme::dim())
                    .child("RDP · 远程桌面")
                    .child(
                        button("rdp-add", "＋ 连接", false)
                            .on_click(cx.listener(|s, _, w, cx| s.open_rdp(None, None, w, cx))),
                    ),
            )
            .when(!self.rdp.items.is_empty(), |el| {
                el.child(self.rdp_sections(cx))
            })
            .when_some(self.rdp.error.clone(), |el, e| {
                el.child(div().px_3().text_xs().text_color(theme::danger()).child(e))
            })
            .child(rows)
    }

    pub(crate) fn render_rdp(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let Overlay::Rdp(form) = &self.overlay else {
            return None;
        };
        let open = form.mode == DialogMode::Edit;
        let had_credential = form
            .id
            .and_then(|id| self.rdp.items.iter().find(|p| p.id == id))
            .is_some_and(|p| p.credential.is_some());
        let dialog = div()
            .id("rdp-dialog")
            .track_focus(&self.remote_focus)
            .on_key_down(
                cx.listener(|s, e: &gpui::KeyDownEvent, w, cx| s.rdp_key(&e.keystroke, w, cx)),
            )
            .flex()
            .flex_col()
            .w(px(480.))
            .max_w(relative(0.95))
            .max_h(relative(0.94))
            .p_4()
            .gap_2()
            .rounded_lg()
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border())
            .shadow_lg()
            .text_sm()
            .text_color(theme::text())
            .child(
                div()
                    .text_base()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child("Windows 远程桌面"),
            );
        let mut panel = div()
            .id("rdp-fields")
            .flex()
            .flex_col()
            .min_h_0()
            .overflow_y_scroll()
            .gap_2()
            .child(div().text_xs().text_color(theme::dim()).child(if open {
                "编辑已保存的配置。更改将在下一次连接时生效。"
            } else if matches!(form.mode, DialogMode::Retry(_)) {
                "重新连接 · 取消将保留原标签和断线信息"
            } else {
                "RDP 直连 · 使用 NLA 验证 · 临时连接不保存密码"
            }));
        if let Some(guest) = &form.guest {
            let token = guest.token;
            panel = panel.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .gap_1()
                    .text_xs()
                    .child(div().text_color(theme::dim()).child(guest.hint))
                    .child(
                        div()
                            .id("guest-addresses")
                            .max_h(px(94.))
                            .overflow_y_scroll()
                            .children(guest.choices.iter().enumerate().map(
                                |(index, (iface, ip))| {
                                    let selected = &form.address == ip;
                                    div()
                                        .id(("guest-address", index))
                                        .debug_selector(move || format!("guest-address-{index}"))
                                        .rounded_md()
                                        .px_2()
                                        .py_1()
                                        .cursor_pointer()
                                        .truncate()
                                        .when(selected, |el| {
                                            el.bg(theme::selected()).text_color(theme::accent())
                                        })
                                        .hover(|el| el.bg(theme::hover()))
                                        .child(format!("{iface}  ·  {ip}"))
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            if let Overlay::Rdp(form) = &mut s.overlay {
                                                form.select_address(token, index);
                                                cx.notify();
                                            }
                                        }))
                                },
                            )),
                    ),
            );
        }
        let fields = [
            (
                "地址",
                "主机名或 IP，可附加 :端口，默认 3389",
                form.address.clone(),
            ),
            (
                "账户",
                "用户名、域\\用户名 或 user@example.com",
                form.username.clone(),
            ),
            (
                "密码",
                if form.remember
                    && form
                        .id
                        .and_then(|id| self.rdp.items.iter().find(|p| p.id == id))
                        .is_some_and(|p| {
                            p.credential.is_some()
                                && p.address == form.address
                                && p.username == form.username
                        })
                {
                    "使用钥匙串密码，输入可替换"
                } else {
                    "Windows 登录密码"
                },
                "•".repeat(form.password.chars().count()),
            ),
            ("名称", "可选，默认使用地址", form.name.clone()),
            ("分组", "可选", form.group.clone()),
        ];
        if form.deleting {
            panel = panel.child(div().child(format!(
                    "确定移除「{}」的保存配置？{}{}",
                    self.rdp
                        .items
                        .iter()
                        .find(|item| Some(item.id) == form.id)
                        .map(Profile::title)
                        .unwrap_or(&form.address),
                    if had_credential {"同时删除对应的钥匙串密码。"}else{""},
                    if open {
                        "已打开的会话会保留。"
                    } else {
                        ""
                    }
                )));
        } else {
            for (index, (label, hint, value)) in fields.into_iter().enumerate() {
                if form.mode == DialogMode::Edit && !cfg!(target_os = "macos") && index == 2 {
                    continue;
                }
                let selected = form.field == index;
                panel = panel.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .flex_shrink_0()
                        .child(
                            div()
                                .w(px(42.))
                                .text_xs()
                                .text_color(theme::dim())
                                .child(label),
                        )
                        .child(
                            div()
                                .id(("rdp-field", index))
                                .flex_1()
                                .min_w_0()
                                .py_2()
                                .px_3()
                                .rounded_md()
                                .cursor_text()
                                .truncate()
                                .bg(theme::bg())
                                .border_1()
                                .border_color(if selected {
                                    theme::accent()
                                } else {
                                    theme::border()
                                })
                                .when(value.is_empty(), |el| el.text_color(theme::faint()))
                                .child(if value.is_empty() {
                                    hint.to_string()
                                } else {
                                    value
                                })
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    if let Overlay::Rdp(f) = &mut s.overlay
                                        && !f.busy
                                    {
                                        f.field = index;
                                        w.focus(&s.remote_focus);
                                        cx.notify()
                                    }
                                })),
                        ),
                );
            }
        }
        if !form.deleting {
            for (id, label, options, enabled, set) in [
                (
                    "rdp-audio",
                    "声音",
                    ["静音", "在本机播放"],
                    form.audio,
                    (|f: &mut RdpDialog, v| f.audio = v) as fn(&mut RdpDialog, bool),
                ),
                (
                    "rdp-display",
                    "显示器",
                    ["跟随窗口", "双屏 · 2 × 1080p"],
                    form.dual_monitor,
                    |f: &mut RdpDialog, v| f.dual_monitor = v,
                ),
            ] {
                panel = panel.child(
                    div()
                        .flex()
                        .items_center()
                        .flex_shrink_0()
                        .gap_3()
                        .child(
                            div()
                                .w(px(42.))
                                .text_xs()
                                .text_color(theme::dim())
                                .child(label),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_1()
                                .p_1()
                                .gap_1()
                                .bg(theme::bg())
                                .rounded_md()
                                .children(options.into_iter().enumerate().map(|(index, text)| {
                                    let selected = enabled == (index == 1);
                                    div()
                                        .id((id, index))
                                        .debug_selector(move || format!("{id}-{index}"))
                                        .flex_1()
                                        .text_center()
                                        .py_1()
                                        .rounded_sm()
                                        .text_xs()
                                        .text_color(if selected {
                                            theme::accent()
                                        } else {
                                            theme::dim()
                                        })
                                        .when(selected, |el| el.bg(theme::selected()))
                                        .when(!form.busy, |el| {
                                            el.cursor_pointer()
                                                .hover(|el| el.text_color(theme::text()))
                                                .on_click(cx.listener(move |s, _, _, cx| {
                                                    if let Overlay::Rdp(f) = &mut s.overlay
                                                        && !f.busy
                                                        && !f.deleting
                                                    {
                                                        set(f, index == 1);
                                                        cx.notify();
                                                    }
                                                }))
                                        })
                                        .child(text)
                                })),
                        ),
                );
            }
        }
        if cfg!(target_os = "macos") && !form.deleting && !form.busy {
            panel = panel.child(
                div()
                    .id("rdp-remember")
                    .debug_selector(|| "rdp-remember".into())
                    .ml(px(54.))
                    .text_xs()
                    .cursor_pointer()
                    .text_color(if form.remember {
                        theme::accent()
                    } else {
                        theme::dim()
                    })
                    .hover(|el| el.text_color(theme::text()))
                    .child(if form.remember {
                        "☑  保存配置时将密码存入 macOS 钥匙串"
                    } else if had_credential {
                        "☐  保存配置时移除已存的钥匙串密码"
                    } else {
                        "☐  保存配置时将密码存入 macOS 钥匙串"
                    })
                    .on_click(cx.listener(|s, _, _, cx| {
                        if let Overlay::Rdp(f) = &mut s.overlay {
                            f.remember = !f.remember;
                            f.error = None;
                            cx.notify()
                        }
                    })),
            );
        }
        let mut actions = div()
            .flex()
            .items_center()
            .justify_end()
            .flex_shrink_0()
            .gap_1()
            .pt_1();
        if form.id.is_some() {
            actions = actions
                .child(
                    button(
                        "rdp-remove",
                        if form.deleting {
                            "确认移除"
                        } else {
                            "移除"
                        },
                        true,
                    )
                    .on_click(cx.listener(|s, _, w, cx| s.submit_rdp(Action::Delete, w, cx))),
                )
                .child(div().flex_1());
        }
        actions = actions.child(button("rdp-cancel", "取消", false).on_click(cx.listener(
            |s, _, w, cx| {
                s.dismiss_overlay(w);
                cx.notify()
            },
        )));
        if !form.deleting {
            actions = actions.child(
                button("rdp-save", "保存", false)
                    .on_click(cx.listener(|s, _, w, cx| s.submit_rdp(Action::Save, w, cx))),
            );
            if !open {
                actions =
                    actions
                        .child(button("rdp-save-connect", "保存并连接", false).on_click(
                            cx.listener(|s, _, w, cx| s.submit_rdp(Action::SaveConnect, w, cx)),
                        ))
                        .child(button("rdp-connect", "连接", false).on_click(
                            cx.listener(|s, _, w, cx| s.submit_rdp(Action::Connect, w, cx)),
                        ));
            }
        }
        if form.busy {
            actions = div()
                .child("正在处理连接配置…")
                .text_xs()
                .text_color(theme::dim())
        }
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme::tint(theme::bg(), 0.68))
                .child(
                    dialog
                        .child(panel)
                        .when_some(form.error.clone(), |d, e| {
                            d.child(div().text_xs().text_color(theme::danger()).child(e))
                        })
                        .child(actions),
                ),
        )
    }

    pub(super) fn render_rdp_state(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let tab = self.active_tab()?;
        let Resource::Rdp(p) = &tab.id else {
            return None;
        };
        if tab.frame.is_some() && tab.challenge.is_none() {
            return None;
        }
        let serial = tab.serial;
        let mut body = div()
            .flex()
            .flex_col()
            .items_center()
            .gap_3()
            .max_w(relative(0.9))
            .text_sm()
            .text_color(theme::text())
            .child(tab.id.detail());
        if let Some(error) = &tab.disconnected {
            let p = p.clone();
            body = body
                .child(
                    div()
                        .text_color(if tab.restored {
                            theme::dim()
                        } else {
                            theme::danger()
                        })
                        .child(error.clone()),
                )
                .child(
                    button(
                        "rdp-retry",
                        if tab.restored {
                            "连接"
                        } else {
                            "重新连接"
                        },
                        false,
                    )
                    .on_click(cx.listener(move |s, _, w, cx| {
                        if !s.active_tab().is_some_and(|t| t.serial == serial) {
                            return;
                        }
                        let profile = s
                            .rdp
                            .items
                            .iter()
                            .find(|item| item.id == p.id)
                            .cloned()
                            .unwrap_or_else(|| (*p).clone());
                        s.open_rdp(Some(&profile), None, w, cx)
                    })),
                );
        } else if let Some(challenge) = &tab.challenge {
            body = body
                .child(
                    div()
                        .text_color(theme::danger())
                        .child("无法验证服务器证书"),
                )
                .child(div().text_xs().child(challenge.description.clone()))
                .child(
                    div()
                        .flex()
                        .gap_3()
                        .child(button("rdp-deny", "取消", false).on_click(
                            cx.listener(move |s, _, _, cx| s.answer_certificate(serial, false, cx)),
                        ))
                        .child(button("rdp-trust", "核对无误，仅本次信任", false).on_click(
                            cx.listener(move |s, _, _, cx| s.answer_certificate(serial, true, cx)),
                        )),
                );
        } else if let Some(seconds) = tab.reconnecting {
            let status = if seconds == 0 {
                "正在恢复远程桌面…".to_owned()
            } else {
                format!("连接中断，{seconds} 秒后重试")
            };
            body = body.child(status).child(
                button("rdp-cancel-resume", "取消重连", false)
                    .on_click(cx.listener(move |s, _, _, cx| s.cancel_resume(serial, cx))),
            );
        } else {
            body = body.child("正在连接 Windows，等待远程桌面…")
        }
        Some(
            div()
                .absolute()
                .size_full()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme::bg())
                .child(body),
        )
    }

    pub(super) fn answer_certificate(&mut self, serial: u64, trust: bool, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_tab_mut()
            && tab.serial == serial
            && let Some(request) = tab.challenge.take()
        {
            let _ = request.reply.send(trust);
            cx.notify();
        }
    }
}

#[cfg(test)]
mod address_tests {
    use super::*;
    fn guest_form(token: uuid::Uuid) -> RdpDialog {
        RdpDialog {
            guest: Some(GuestAddresses {
                token,
                choices: vec![],
                hint: "",
                edited: false,
            }),
            ..Default::default()
        }
    }
    #[test]
    fn delayed_lookup_never_retargets_another_dialog_or_user_input() {
        let token = uuid::Uuid::new_v4();
        let mut form = guest_form(token);
        let one = vec![("lan".into(), "192.0.2.1".into())];
        form.apply_addresses(uuid::Uuid::new_v4(), Ok(one.clone()));
        assert!(form.address.is_empty());
        form.address = "manual".into();
        form.apply_addresses(token, Ok(one.clone()));
        assert_eq!(form.address, "manual");
        form.address.clear();
        form.guest.as_mut().unwrap().edited = true;
        form.apply_addresses(token, Ok(one.clone()));
        assert!(form.address.is_empty());
        let mut form = guest_form(token);
        form.apply_addresses(token, Ok(one));
        assert_eq!(form.address, "192.0.2.1");
        assert_eq!(form.field, 1);
    }
    #[test]
    fn choosing_a_different_nic_clears_credentials_and_brackets_ipv6() {
        let token = uuid::Uuid::new_v4();
        let mut form = guest_form(token);
        form.apply_addresses(
            token,
            Ok(vec![
                ("lan".into(), "192.0.2.1".into()),
                ("lan2".into(), "2001:db8::1".into()),
            ]),
        );
        assert!(form.address.is_empty());
        form.select_address(token, 0);
        form.username = "guest".into();
        *form.password = "fixture".into();
        form.remember = true;
        form.select_address(token, 1);
        assert!(form.password.is_empty() && !form.remember);
        assert_eq!(form.profile().unwrap().address, "[2001:db8::1]:3389");
    }

    #[gpui::test]
    fn navigation_allows_lookup_and_editing_an_address_clears_the_previous_password(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(crate::tests::manager);
        cx.update(|w, app| {
            view.update(app, |s, cx| {
                s.incus.vms[0].state = crate::incus::Status::Running;
                s.open_vm_rdp(s.incus.vms[0].id.clone(), w, cx);
                s.rdp_key(&gpui::Keystroke::parse("tab").unwrap(), w, cx);
                let Overlay::Rdp(form) = &mut s.overlay else {
                    panic!()
                };
                let token = form.guest.as_ref().unwrap().token;
                form.apply_addresses(token, Ok(vec![("eth0".into(), "192.0.2.3".into())]));
                assert_eq!(form.address, "192.0.2.3");
                form.field = 0;
                *form.password = "typed".into();
                form.remember = true;
                s.rdp_key(&gpui::Keystroke::parse("backspace").unwrap(), w, cx);
                let Overlay::Rdp(form) = &s.overlay else {
                    panic!()
                };
                assert!(form.password.is_empty() && !form.remember);
            })
        });
    }
}
