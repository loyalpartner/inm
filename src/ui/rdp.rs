use super::direct::{DialogMode, DirectDialog, Protocol};
use super::remotes::button;
use crate::profiles::Action;
use crate::rdp::{Activity, Change};
use crate::rdp_credentials::Request;
use crate::{Overlay, Resource, Workspace, rdp::Profile, rdp_session, theme};
use gpui::{
    AppContext, Context, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px, relative,
};
use std::sync::Arc;
use zeroize::Zeroizing;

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

impl Workspace {
    fn profile_tab(&self, id: uuid::Uuid) -> Option<&crate::ConsoleTab> {
        self.tabs
            .iter()
            .find(|t| matches!(&t.id, Resource::Rdp(p) if p.id == id))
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

    pub(crate) fn open_rdp(
        &mut self,
        profile: Option<&Profile>,
        error: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.release_input();
        let mut form = DirectDialog::new(Protocol::Rdp);
        form.error = error;
        if let Some(p) = profile {
            form.id = self
                .rdp
                .items
                .iter()
                .any(|item| item.id == p.id)
                .then_some(p.id);
            form.remember =
                cfg!(target_os = "macos") && form.id.is_some() && p.credential.is_some();
            form.set_target(self.profile_tab(p.id), &p.address, &p.name, &p.group);
            form.username = p.username.clone();
            form.audio = p.audio;
            form.dual_monitor = p.dual_monitor;
        }
        self.overlay = Overlay::Direct(Box::new(form));
        window.focus(&self.remote_focus);
        cx.notify();
    }

    pub(super) fn submit_rdp(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Overlay::Direct(form) = &mut self.overlay else {
            return;
        };
        let profile = if action == Action::Delete {
            let Some(p) = self.rdp.items.iter().find(|item| Some(item.id) == form.id) else {
                return;
            };
            p.clone()
        } else {
            match form.rdp_profile() {
                Ok(p) => p,
                Err(e) => {
                    form.error = Some(e);
                    return;
                }
            }
        };
        if action.connects() && form.password.is_empty() && !form.remember {
            form.focus_password();
            form.error = Some("请输入 Windows 登录密码".into());
            return;
        }
        let token = form.begin_request();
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
                let Some(form) = s.finish_direct_request(token) else {
                    return;
                };
                cx.notify();
                let (prepared, provider) = match result {
                    Ok(data) => data,
                    Err(error) => {
                        form.focus_password();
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
        let Overlay::Direct(form) = &self.overlay else {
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
                    && let Overlay::Direct(form) = &mut self.overlay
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

    pub(super) fn cancel_resume(&mut self, serial: u64, cx: &mut Context<Self>) {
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
            .max_h(relative(if !self.vnc.items.is_empty() {
                0.35
            } else if self.incus.vms.len() <= 2 {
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
