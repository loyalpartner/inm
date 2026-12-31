use super::remotes::button;
use crate::profiles::Action;
use crate::{Overlay, Resource, Workspace, rdp::Profile, theme};
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled,
    Window, div, prelude::FluentBuilder, px, relative,
};
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

// Freeze the action while the user types. A disconnect must not change
// Enter from saving an edit to launching a new connection.
#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum DialogMode {
    #[default]
    Connect,
    Edit,
    Retry(u64),
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum Protocol {
    #[default]
    Rdp,
    Vnc,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Field {
    #[default]
    Address,
    Username,
    Password,
    Name,
    Group,
}

impl Field {
    fn identifies_target(self) -> bool {
        matches!(self, Self::Address | Self::Username)
    }
}

#[derive(Default)]
pub(crate) struct DirectDialog {
    protocol: Protocol,
    pub(super) id: Option<Uuid>,
    // Temporary connections have no saved ID. Track the failed session
    // separately so cancelling a retry never destroys the only snapshot.
    pub(super) mode: DialogMode,
    pub(super) address: String,
    guest: Option<GuestAddresses>,
    pub(super) username: String,
    pub(super) password: Zeroizing<String>,
    pub(super) name: String,
    pub(super) group: String,
    field: Field,
    pub(super) error: Option<String>,
    deleting: bool,
    pub(super) remember: bool,
    pub(super) audio: bool,
    pub(super) dual_monitor: bool,
    pending: Option<Uuid>,
}

struct GuestAddresses {
    token: Uuid,
    choices: Vec<(String, String)>,
    hint: &'static str,
    edited: bool,
}

impl GuestAddresses {
    fn can_select_all(&self) -> bool {
        (2..=crate::profiles::Target::LIMIT).contains(&self.choices.len())
    }
}

impl DirectDialog {
    pub(super) fn new(protocol: Protocol) -> Self {
        Self {
            protocol,
            ..Self::default()
        }
    }

    pub(super) fn set_target(
        &mut self,
        tab: Option<&crate::ConsoleTab>,
        address: &str,
        name: &str,
        group: &str,
    ) {
        self.address = address.to_owned();
        self.name = name.to_owned();
        self.group = group.to_owned();
        self.mode = match tab {
            Some(t) if t.disconnected.is_some() => DialogMode::Retry(t.serial),
            Some(_) => DialogMode::Edit,
            None => DialogMode::Connect,
        };
        if self.mode != DialogMode::Edit {
            self.field = Field::Password;
        }
    }

    // The visible fields also define keyboard order. VNC never exposes an
    // account field or an editable password on an already connected tab.
    fn fields(&self) -> &'static [Field] {
        use Field::*;
        let editing = self.mode == DialogMode::Edit;
        match self.protocol {
            Protocol::Vnc if editing => &[Address, Name, Group],
            Protocol::Vnc => &[Address, Password, Name, Group],
            Protocol::Rdp if editing && !cfg!(target_os = "macos") => {
                &[Address, Username, Name, Group]
            }
            Protocol::Rdp => &[Address, Username, Password, Name, Group],
        }
    }

    fn advance(&mut self, reverse: bool) {
        let fields = self.fields();
        let index = fields
            .iter()
            .position(|field| *field == self.field)
            .unwrap();
        let step = if reverse { fields.len() - 1 } else { 1 };
        self.field = fields[(index + step) % fields.len()];
    }

    pub(super) fn focus_password(&mut self) {
        if self.fields().contains(&Field::Password) {
            self.field = Field::Password;
        }
    }

    pub(super) fn begin_request(&mut self) -> Uuid {
        let token = Uuid::new_v4();
        self.pending = Some(token);
        token
    }

    fn busy(&self) -> bool {
        self.pending.is_some()
    }

    fn apply_addresses(&mut self, token: Uuid, result: Result<Vec<(String, String)>, String>) {
        if self.busy() {
            return;
        }
        let after_address = self.fields()[1];
        let Some(guest) = self.guest.as_mut().filter(|g| g.token == token) else {
            return;
        };
        let Ok(choices) = result else {
            guest.hint = "无法读取来宾网络，请手动填写本机可达的地址";
            return;
        };
        guest.hint = match choices.as_slice() {
            [] => "未发现可用地址，请手动填写",
            [(_, ip)] if !guest.edited && self.address.is_empty() && self.password.is_empty() => {
                self.address = ip.clone();
                if self.field == Field::Address {
                    self.field = after_address;
                }
                "已填入来宾地址，可手动修改。请确认本机能直接访问该地址"
            }
            _ => "选择本机可达的网卡地址，或手动填写",
        };
        guest.choices = choices;
    }

    fn select_address(&mut self, token: Uuid, index: usize) {
        if self.busy() {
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
        self.use_guest_address(ip.clone());
    }

    fn choose_all(&mut self, token: Uuid) {
        if self.busy() {
            return;
        }
        let Some(guest) = self.guest.as_ref().filter(|g| g.token == token) else {
            return;
        };
        if !guest.can_select_all() {
            return;
        }
        let addresses = guest
            .choices
            .iter()
            .map(|(_, ip)| ip.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        self.use_guest_address(addresses);
    }

    fn use_guest_address(&mut self, address: String) {
        if self.address != address {
            self.clear_login();
            self.address = address;
        }
        self.error = None;
        self.field = self.fields()[1];
    }

    fn clear_login(&mut self) {
        self.password.zeroize();
        self.remember = false;
    }

    fn field_mut(&mut self) -> &mut String {
        match self.field {
            Field::Address => &mut self.address,
            Field::Username => &mut self.username,
            Field::Password => &mut self.password,
            Field::Name => &mut self.name,
            Field::Group => &mut self.group,
        }
    }
    pub(super) fn rdp_profile(&self) -> Result<Profile, String> {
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
    pub(super) fn open_vm_desktop(
        &mut self,
        id: crate::VmId,
        protocol: Protocol,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.incus.vms.iter().any(|v| v.id == id && v.running()) {
            return;
        }
        match protocol {
            Protocol::Rdp => self.open_rdp(None, None, window, cx),
            Protocol::Vnc => self.open_vnc(None, window, cx),
        }
        let Overlay::Direct(form) = &mut self.overlay else {
            return;
        };
        form.name = id.name.to_string();
        form.group = format!("{}/{}", self.incus.current_remote, id.project);
        let token = Uuid::new_v4();
        form.guest = Some(GuestAddresses {
            token,
            choices: vec![],
            hint: "正在读取来宾网卡… 也可直接输入地址",
            edited: false,
        });
        let remote = self.incus.remote.clone();
        cx.spawn(async move |this, cx| {
            let result = crate::session::runtime()
                .spawn(async move { crate::incus::desktop_addresses(remote?.as_ref(), &id).await })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update(cx, |s, cx| {
                if let Overlay::Direct(form) = &mut s.overlay {
                    form.apply_addresses(token, result);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // A late save/keychain result belongs only to the form that submitted it.
    pub(super) fn finish_direct_request(&mut self, token: Uuid) -> Option<&mut DirectDialog> {
        let Overlay::Direct(form) = &mut self.overlay else {
            return None;
        };
        if form.pending != Some(token) {
            return None;
        }
        form.pending = None;
        Some(form)
    }

    fn submit_direct(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let Overlay::Direct(form) = &mut self.overlay else {
            return;
        };
        if form.busy() || (form.mode == DialogMode::Edit && action.connects()) {
            return;
        }
        cx.notify();
        form.error = None;
        if action == Action::Delete && !form.deleting {
            form.deleting = true;
            return;
        }
        match form.protocol {
            Protocol::Rdp => self.submit_rdp(action, window, cx),
            Protocol::Vnc => self.submit_vnc(action, window, cx),
        }
    }

    fn direct_key(&mut self, key: &gpui::Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let Overlay::Direct(form) = &mut self.overlay else {
            return;
        };
        cx.notify();
        if form.busy() {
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
        let previous = form
            .field
            .identifies_target()
            .then(|| form.field_mut().clone());
        match key.key.as_str() {
            "tab" => {
                form.advance(key.modifiers.shift);
                return;
            }
            "enter" if form.mode == DialogMode::Edit => {
                return self.submit_direct(Action::Save, window, cx);
            }
            "enter" if form.field.identifies_target() => {
                form.advance(false);
                return;
            }
            "enter" => return self.submit_direct(Action::Connect, window, cx),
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
            if form.field == Field::Address
                && let Some(guest) = &mut form.guest
            {
                guest.edited = true;
            }
            if !form.password.is_empty() || form.id.is_some() {
                form.clear_login();
            }
        }
    }

    pub(crate) fn render_direct(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let Overlay::Direct(form) = &self.overlay else {
            return None;
        };
        let open = form.mode == DialogMode::Edit;
        let vnc = form.protocol == Protocol::Vnc;
        let prefix = if vnc { "vnc" } else { "rdp" };
        let had_credential = !vnc
            && form
                .id
                .and_then(|id| self.rdp.items.iter().find(|p| p.id == id))
                .is_some_and(|p| p.credential.is_some());
        let dialog = div()
            .id("direct-dialog")
            .track_focus(&self.remote_focus)
            .on_key_down(
                cx.listener(|s, e: &gpui::KeyDownEvent, w, cx| s.direct_key(&e.keystroke, w, cx)),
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
                    .child(if vnc {
                        "VNC 远程桌面"
                    } else {
                        "Windows 远程桌面"
                    }),
            );
        let mut panel = div()
            .id("direct-fields")
            .flex()
            .flex_col()
            .min_h_0()
            .overflow_y_scroll()
            .gap_2()
            .child(div().text_xs().text_color(theme::dim()).child(if open {
                "编辑已保存的配置。更改将在下一次连接时生效。"
            } else if vnc {
                "连接未加密，请仅在可信网络或 SSH 隧道中使用。密码仅用于本次连接。连接 Mac 请使用「屏幕共享」中的 VNC 专用密码。"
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
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .child(div().flex_1().text_color(theme::dim()).child(guest.hint))
                            .when(guest.can_select_all(), |el| {
                                el.child(
                                    button("guest-all", "全部地址 · 自动选择", false).on_click(
                                        cx.listener(move |s, _, _, cx| {
                                            if let Overlay::Direct(form) = &mut s.overlay {
                                                form.choose_all(token);
                                                cx.notify()
                                            }
                                        }),
                                    ),
                                )
                            }),
                    )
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
                                            if let Overlay::Direct(form) = &mut s.overlay {
                                                form.select_address(token, index);
                                                cx.notify();
                                            }
                                        }))
                                },
                            )),
                    ),
            );
        }
        if form.deleting {
            panel = panel.child(div().child(format!(
                    "确定移除「{}」的保存配置？{}{}",
                    if vnc {
                        self.vnc
                            .items
                            .iter()
                            .find(|p| Some(p.id) == form.id)
                            .map(|p| p.title())
                    } else {
                        self.rdp
                            .items
                            .iter()
                            .find(|item| Some(item.id) == form.id)
                            .map(Profile::title)
                    }
                    .unwrap_or(&form.address),
                    if had_credential {
                        "同时删除对应的钥匙串密码。"
                    } else {
                        ""
                    },
                    if open {
                        "已打开的会话会保留。"
                    } else {
                        ""
                    }
                )));
        } else {
            for &field in form.fields() {
                let (label, hint, value) = match field {
                    Field::Address => (
                        "地址",
                        if vnc {
                            "主机名或 IP，可附加 :端口，默认 5900"
                        } else {
                            "主机名或 IP，可附加 :端口，默认 3389"
                        },
                        form.address.clone(),
                    ),
                    Field::Username => (
                        "账户",
                        "用户名、域\\用户名 或 user@example.com",
                        form.username.clone(),
                    ),
                    Field::Password => (
                        "密码",
                        if vnc {
                            "最多 8 字节，留空表示免认证"
                        } else if form.remember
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
                    Field::Name => ("名称", "可选，默认使用地址", form.name.clone()),
                    Field::Group => ("分组", "可选", form.group.clone()),
                };
                let selected = form.field == field;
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
                                .id(("direct-field", field as usize))
                                .flex_1()
                                .min_w_0()
                                .py_2()
                                .px_3()
                                .rounded_md()
                                .cursor_text()
                                .debug_selector(move || format!("direct-{field:?}"))
                                .bg(theme::bg())
                                .border_1()
                                .border_color(if selected {
                                    theme::accent()
                                } else {
                                    theme::border()
                                })
                                .child(super::input_text(
                                    value,
                                    hint,
                                    (selected && !form.busy()).then_some(&self.remote_focus),
                                ))
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    if let Overlay::Direct(f) = &mut s.overlay
                                        && !f.busy()
                                    {
                                        f.field = field;
                                        w.focus(&s.remote_focus);
                                        cx.notify()
                                    }
                                })),
                        ),
                );
                if field == Field::Address
                    && (form.field == field || form.address.contains([',', '，']))
                {
                    panel = panel.child(
                        div()
                            .pl(px(54.))
                            .text_xs()
                            .text_color(theme::dim())
                            .child("同一台电脑的多个地址用逗号分隔，自动选最先连通的地址。"),
                    );
                }
            }
        }
        if !vnc && !form.deleting {
            for (id, label, options, enabled, set) in [
                (
                    "rdp-audio",
                    "声音",
                    ["静音", "在本机播放"],
                    form.audio,
                    (|f: &mut DirectDialog, v| f.audio = v) as fn(&mut DirectDialog, bool),
                ),
                (
                    "rdp-display",
                    "显示器",
                    ["跟随窗口", "双屏 · 2 × 1080p"],
                    form.dual_monitor,
                    |f: &mut DirectDialog, v| f.dual_monitor = v,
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
                                        .when(!form.busy(), |el| {
                                            el.cursor_pointer()
                                                .hover(|el| el.text_color(theme::text()))
                                                .on_click(cx.listener(move |s, _, _, cx| {
                                                    if let Overlay::Direct(f) = &mut s.overlay
                                                        && !f.busy()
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
        if !vnc && cfg!(target_os = "macos") && !form.deleting && !form.busy() {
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
                        if let Overlay::Direct(f) = &mut s.overlay {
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
                        format!("{prefix}-remove"),
                        if form.deleting {
                            "确认移除"
                        } else {
                            "移除"
                        },
                        true,
                    )
                    .on_click(cx.listener(|s, _, w, cx| s.submit_direct(Action::Delete, w, cx))),
                )
                .child(div().flex_1());
        }
        actions = actions.child(button(format!("{prefix}-cancel"), "取消", false).on_click(
            cx.listener(|s, _, w, cx| {
                s.dismiss_overlay(w);
                cx.notify()
            }),
        ));
        if !form.deleting {
            actions = actions.child(
                button(format!("{prefix}-save"), "保存", false)
                    .on_click(cx.listener(|s, _, w, cx| s.submit_direct(Action::Save, w, cx))),
            );
            if !open {
                actions = actions
                    .child(
                        button(format!("{prefix}-save-connect"), "保存并连接", false).on_click(
                            cx.listener(|s, _, w, cx| s.submit_direct(Action::SaveConnect, w, cx)),
                        ),
                    )
                    .child(button(format!("{prefix}-connect"), "连接", false).on_click(
                        cx.listener(|s, _, w, cx| s.submit_direct(Action::Connect, w, cx)),
                    ));
            }
        }
        if form.busy() {
            actions = div()
                .child(if form.address.contains([',', '，']) {
                    "正在处理配置，连接时自动选择最快地址…"
                } else {
                    "正在处理连接配置…"
                })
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

    pub(super) fn render_direct_state(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let tab = self.active_tab()?;
        let vnc = match tab.id {
            Resource::Rdp(_) => false,
            Resource::Vnc(_) => true,
            Resource::Incus { .. } => return None,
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
            let id = tab.id.clone();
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
                        if vnc { "vnc-retry" } else { "rdp-retry" },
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
                        match &id {
                            Resource::Rdp(p) => {
                                let profile = s
                                    .rdp
                                    .items
                                    .iter()
                                    .find(|item| item.id == p.id)
                                    .unwrap_or(p)
                                    .clone();
                                s.open_rdp(Some(&profile), None, w, cx)
                            }
                            Resource::Vnc(p) => {
                                let profile = s
                                    .vnc
                                    .items
                                    .iter()
                                    .find(|item| item.id == p.id)
                                    .unwrap_or(p)
                                    .clone();
                                s.open_vnc(Some(&profile), w, cx)
                            }
                            Resource::Incus { .. } => {}
                        }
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
            body = body.child(if vnc {
                "正在连接 VNC，等待远程桌面…"
            } else {
                "正在连接 Windows，等待远程桌面…"
            })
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
}

#[cfg(test)]
mod address_tests {
    use super::*;
    fn guest_form(token: Uuid) -> DirectDialog {
        DirectDialog {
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
    fn vnc_focus_skips_username_and_hidden_password_in_both_directions() {
        let token = Uuid::new_v4();
        let mut form = guest_form(token);
        form.protocol = Protocol::Vnc;
        form.apply_addresses(token, Ok(vec![("en0".into(), "192.0.2.1".into())]));
        assert_eq!(form.field, Field::Password);
        form.advance(true);
        assert_eq!(form.field, Field::Address);
        form.mode = DialogMode::Edit;
        form.advance(false);
        assert_eq!(form.field, Field::Name);
        form.advance(true);
        assert_eq!(form.field, Field::Address);
    }

    #[gpui::test]
    fn a_late_save_cannot_complete_a_new_dialog(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(crate::tests::manager);
        cx.update(|_, app| {
            view.update(app, |s, _| {
                let old = DirectDialog::new(Protocol::Vnc).begin_request();
                let mut new = DirectDialog::new(Protocol::Vnc);
                let current = new.begin_request();
                s.overlay = Overlay::Direct(Box::new(new));
                assert!(s.finish_direct_request(old).is_none());
                assert!(s.finish_direct_request(current).is_some());
                assert!(s.finish_direct_request(current).is_none());
            })
        });
    }

    #[test]
    fn delayed_lookup_never_retargets_another_dialog_or_user_input() {
        let token = Uuid::new_v4();
        let mut form = guest_form(token);
        let one = vec![("lan".into(), "192.0.2.1".into())];
        form.apply_addresses(Uuid::new_v4(), Ok(one.clone()));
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
        assert_eq!(form.field, Field::Username);
    }
    #[test]
    fn choosing_a_different_nic_clears_credentials_and_brackets_ipv6() {
        let token = Uuid::new_v4();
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
        assert_eq!(form.rdp_profile().unwrap().address, "[2001:db8::1]:3389");
        form.password.push_str("old");
        form.remember = true;
        form.choose_all(token);
        assert!(form.password.is_empty() && !form.remember);
        assert!(
            form.rdp_profile()
                .unwrap()
                .address
                .ends_with(", [2001:db8::1]:3389")
        );
    }

    #[gpui::test]
    fn navigation_allows_lookup_and_editing_an_address_clears_the_previous_password(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(crate::tests::manager);
        cx.update(|w, app| {
            view.update(app, |s, cx| {
                s.incus.vms[0].state = crate::incus::Status::Running;
                s.open_vm_desktop(s.incus.vms[0].id.clone(), Protocol::Rdp, w, cx);
                s.direct_key(&gpui::Keystroke::parse("tab").unwrap(), w, cx);
                let Overlay::Direct(form) = &mut s.overlay else {
                    panic!()
                };
                let token = form.guest.as_ref().unwrap().token;
                form.apply_addresses(token, Ok(vec![("eth0".into(), "192.0.2.3".into())]));
                assert_eq!(form.address, "192.0.2.3");
                form.field = Field::Address;
                *form.password = "typed".into();
                form.remember = true;
                s.direct_key(&gpui::Keystroke::parse("backspace").unwrap(), w, cx);
                let Overlay::Direct(form) = &s.overlay else {
                    panic!()
                };
                assert!(form.password.is_empty() && !form.remember);
            })
        });
    }
}
