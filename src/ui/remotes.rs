//! Incus remote management. Ordinary switching is local to this window.
//! Only the explicit "设为默认" action changes the CLI default.
use crate::{
    Overlay, Workspace, incus_remote,
    remote_command::{Action, Change},
    theme,
};
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px, relative,
};

#[derive(Default)]
pub(crate) struct RemoteManager {
    form: Option<Change>,
    pending: Vec<crate::lan::Incus>,
    editing_name: bool,
    busy: bool,
    error: Option<String>,
    notice: Option<String>,
}

pub(super) fn button(
    id: impl Into<SharedString>,
    label: &'static str,
    danger: bool,
) -> gpui::Stateful<gpui::Div> {
    let id = id.into();
    let primary = id == "add-remote"
        || id == "remote-save"
        || matches!(id.as_ref(), "lan-confirm" | "lan-apply" | "lan-browse")
        || id == "rdp-connect"
        || id == "vnc-connect";
    div()
        .debug_selector(|| id.to_string())
        .id(id)
        .flex_shrink_0()
        .cursor_pointer()
        .rounded_md()
        .px_2()
        .py_1()
        .text_xs()
        .text_color(if danger {
            theme::danger()
        } else {
            theme::accent()
        })
        .when(primary, |s| {
            s.px_3()
                .py_1p5()
                .bg(if danger {
                    gpui::rgb(0xaa3434)
                } else {
                    gpui::rgb(0x126ca1)
                })
                .text_color(gpui::rgb(0xffffff))
                .hover(move |s| {
                    s.bg(if danger {
                        gpui::rgb(0xbf3b3b)
                    } else {
                        gpui::rgb(0x127fb8)
                    })
                })
        })
        .when(!primary, |s| s.hover(|s| s.bg(theme::hover())))
        .child(label)
}

fn pending_dir() -> Option<std::path::PathBuf> {
    crate::profiles::config_path(crate::lan::PENDING)?
        .parent()
        .map(std::path::Path::to_owned)
}

impl RemoteManager {
    fn forget(&mut self, item: &crate::lan::Incus) {
        if let Some(dir) = pending_dir() {
            match crate::lan::remove_pending(&dir, item) {
                Ok(()) => self.pending.retain(|p| p != item),
                Err(e) => self.error = Some(e),
            }
        }
    }
}

impl Workspace {
    pub(crate) fn open_remotes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.release_input();
        let mut manager = RemoteManager::default();
        match incus_remote::list_remotes() {
            Ok(entries) => self.replace_remotes(entries, window, cx),
            Err(e) => manager.error = Some(e),
        }
        if let Some(dir) = pending_dir() {
            match crate::lan::pending(&dir) {
                Ok(items) => manager.pending = items,
                Err(e) => manager.error = Some(e),
            }
        }
        self.overlay = Overlay::Remotes(Box::new(manager));
        window.focus(&self.remote_focus);
        cx.notify();
    }

    pub(super) fn add_remote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_remotes(window, cx);
        self.edit_remote(Action::Add, String::new(), cx);
    }

    fn edit_remote(&mut self, action: Action, name: String, cx: &mut Context<Self>) {
        let Overlay::Remotes(m) = &mut self.overlay else {
            return;
        };
        let value = match action {
            Action::Address => self
                .incus
                .remotes
                .iter()
                .find(|e| e.name == name)
                .map(|e| e.address.clone())
                .unwrap_or_default(),
            Action::Rename => name.clone(),
            _ => String::new(),
        };
        m.form = Some(Change {
            action,
            name,
            value,
        });
        m.editing_name = action == Action::Add;
        m.error = None;
        m.notice = None;
        cx.notify();
    }

    fn leave_remote_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Overlay::Remotes(m) = &mut self.overlay else {
            return;
        };
        if m.busy {
            return;
        }
        if m.form.take().is_some() {
            m.error = None;
        } else {
            self.dismiss_overlay(window);
        }
        cx.notify();
    }

    fn remote_key(&mut self, key: &gpui::Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let Overlay::Remotes(m) = &mut self.overlay else {
            return;
        };
        if m.busy {
            return;
        }
        if key.key == "escape" {
            self.leave_remote_form(window, cx);
            return;
        }
        let Some(form) = m.form.as_mut() else {
            return;
        };
        if key.key == "enter" {
            if m.editing_name {
                m.editing_name = false;
            } else if form.action != Action::Remove {
                self.save_remote(window, cx);
                return;
            }
            cx.notify();
            return;
        }
        if matches!(form.action, Action::Default | Action::Remove) {
            return;
        }
        let field = if m.editing_name {
            &mut form.name
        } else {
            &mut form.value
        };
        let shortcut = key.modifiers.platform || key.modifiers.control;
        match key.key.as_str() {
            "tab" if form.action == Action::Add => m.editing_name = !m.editing_name,
            "backspace" if shortcut => field.clear(),
            "backspace" => {
                field.pop();
            }
            "v" if shortcut => {
                if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                    let text = text.trim();
                    if text.len() > 16384 || text.chars().any(char::is_control) {
                        m.error = Some("请粘贴单行内容，最多 16384 字节".into());
                        cx.notify();
                        return;
                    }
                    *field = text.to_owned();
                }
            }
            _ if !shortcut => {
                if let Some(text) = &key.key_char
                    && !text.chars().any(char::is_control)
                    && field.len() + text.len() <= 16384
                {
                    field.push_str(text);
                }
            }
            _ => return,
        }
        m.error = None;
        cx.notify();
    }

    fn save_remote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Overlay::Remotes(m) = &mut self.overlay else {
            return;
        };
        if m.busy {
            return;
        }
        let Some(change) = m.form.take() else {
            return;
        };
        if let Err(e) = change.validate(&self.incus.remotes, &self.incus.current_remote) {
            m.error = Some(e);
            m.form = Some(change);
            cx.notify();
            return;
        }
        // Saving the current URL is a no-op. Running set-url here used to
        // discard both the favorites and the scores of an unchanged server.
        if change.action == Action::Address
            && self
                .incus
                .remotes
                .iter()
                .any(|r| r.name == change.name && r.address == change.value)
        {
            m.error = None;
            m.notice = Some("远端地址未更改".into());
            cx.notify();
            return;
        }
        m.busy = true;
        m.error = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = crate::session::runtime()
                .spawn(async move {
                    let result = change.run().await;
                    (change, result)
                })
                .await;
            this.update_in(cx, |state, window, cx| {
                let Overlay::Remotes(m) = &mut state.overlay else {
                    return;
                };
                m.busy = false;
                cx.notify();
                let Ok((change, result)) = result else {
                    m.error = Some("远端管理任务已中断，请刷新配置".into());
                    return;
                };
                if let Err(e) = result {
                    m.form = Some(change);
                    m.error = Some(e);
                    return;
                }
                m.notice = Some(format!("{} · {}已完成", change.name, change.action.label()));
                let entries = incus_remote::list_remotes().unwrap_or_else(|error| {
                    m.error = Some(error);
                    // Do not use an old address after a successful mutation,
                    // even if the CLI configuration cannot be read back yet.
                    let mut fallback = state.incus.remotes.clone();
                    if matches!(change.action, Action::Remove | Action::Address) {
                        fallback.retain(|r| r.name != change.name);
                    } else if change.action == Action::Rename
                        && let Some(r) = fallback.iter_mut().find(|r| r.name == change.name)
                    {
                        r.name = change.value.clone();
                    }
                    fallback
                });
                if change.action == Action::Add
                    && let Some(item) = m.pending.iter().find(|p| p.name == change.name).cloned()
                {
                    m.forget(&item);
                }
                let address_changed = change.action == Action::Address
                    && state
                        .incus
                        .remotes
                        .iter()
                        .find(|r| r.name == change.name)
                        .is_some_and(|old| !entries.iter().any(|r| r.same_target(old)));
                if (address_changed || matches!(change.action, Action::Rename | Action::Remove))
                    && let Some(endpoint) = state.endpoint(&change.name)
                {
                    state.record_activity(
                        crate::navigation::Change::RenameRemote {
                            old: change.name.clone(),
                            endpoint,
                            new: (change.action == Action::Rename).then(|| change.value.clone()),
                        },
                        cx,
                    );
                }
                if change.action == Action::Rename {
                    state.rekey_remote(&change.name, Some(&change.value));
                    if let Some(r) = state
                        .incus
                        .remotes
                        .iter_mut()
                        .find(|r| r.name == change.name)
                    {
                        r.name = change.value.clone();
                    }
                    if state.incus.current_remote == change.name {
                        state.incus.current_remote = change.value.into();
                    }
                    // The renamed entry may already match the reloaded list.
                    state.reload_inventory(cx);
                }
                state.replace_remotes(entries, window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn pending_row(
        &self,
        index: usize,
        p: &crate::lan::Incus,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let item = p.clone();
        let remove = p.clone();
        let conflict = self.incus.remotes.iter().any(|r| r.name == p.name);
        div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .py_2()
            .child(
                div().flex_1().min_w_0().child(p.name.clone()).child(
                    div()
                        .text_xs()
                        .text_color(theme::dim())
                        .child(p.address.clone()),
                ),
            )
            .child(div().text_xs().text_color(theme::dim()).child(if conflict {
                "名称已占用"
            } else {
                "待授权"
            }))
            .when(!conflict, |el| {
                el.child(
                    button(format!("authorize-{index}"), "去授权", false).on_click(cx.listener(
                        move |s, _, _, cx| {
                            if let Overlay::Remotes(m) = &mut s.overlay
                                && !m.busy
                                && m.pending.contains(&item)
                            {
                                m.form = Some(item.register());
                                m.editing_name = false;
                                m.error = None;
                                m.notice = Some("请核对地址，必要时用新信任令牌替换地址。".into());
                                cx.notify()
                            }
                        },
                    )),
                )
            })
            .child(
                button(format!("discard-{index}"), "忽略", false).on_click(cx.listener(
                    move |s, _, _, cx| {
                        if let Overlay::Remotes(m) = &mut s.overlay
                            && !m.busy
                        {
                            m.forget(&remove);
                            cx.notify()
                        }
                    },
                )),
            )
    }

    pub(crate) fn render_remotes(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let Overlay::Remotes(m) = &self.overlay else {
            return None;
        };
        let mut panel = div()
            .id("remote-manager")
            .track_focus(&self.remote_focus)
            .on_key_down(
                cx.listener(|s, e: &gpui::KeyDownEvent, w, cx| s.remote_key(&e.keystroke, w, cx)),
            )
            .flex()
            .flex_col()
            .w(px(680.))
            .max_w(relative(0.95))
            .max_h(relative(0.85))
            .when(m.form.is_some(), |s| s.overflow_y_scroll())
            .p_4()
            .gap_3()
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border())
            .rounded_lg()
            .shadow_lg()
            .text_sm()
            .text_color(theme::text())
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_base()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(if let Some(form) = &m.form {
                                format!(
                                    "Incus  /  {}  {}",
                                    form.action.label(),
                                    if form.action == Action::Add {
                                        ""
                                    } else {
                                        form.name.as_str()
                                    }
                                )
                            } else {
                                "Incus 远端管理".to_owned()
                            }),
                    )
                    .when(!m.busy, |row| {
                        row.child(
                            button(
                                "remote-back",
                                if m.form.is_some() { "取消" } else { "关闭" },
                                false,
                            )
                            .on_click(cx.listener(|s, _, w, cx| s.leave_remote_form(w, cx))),
                        )
                    }),
            );
        if m.busy {
            panel = panel.child("正在更新 Incus 配置…");
        } else if let Some(form) = &m.form {
            let field =
                |id: &'static str, content: String, placeholder: &'static str, name: bool| {
                    let selected = m.editing_name == name;
                    div()
                        .id(id)
                        .debug_selector(move || id.to_string())
                        .px_3()
                        .py_2()
                        .bg(theme::bg())
                        .border_1()
                        .rounded_md()
                        .cursor_text()
                        .border_color(if selected {
                            theme::accent()
                        } else {
                            theme::border()
                        })
                        .text_color(theme::text())
                        .child(super::input_text(
                            content,
                            placeholder,
                            selected.then_some(&self.remote_focus),
                        ))
                        .on_click(cx.listener(move |s, _, w, cx| {
                            if let Overlay::Remotes(m) = &mut s.overlay {
                                w.focus(&s.remote_focus);
                                m.editing_name = name;
                                cx.notify();
                            }
                        }))
                };
            let hint = match form.action {
                Action::Add => {
                    "粘贴 Incus 信任令牌，或填写已信任的 HTTPS 地址。令牌将作为 CLI 参数传递，可能短暂出现在进程列表中。"
                }
                Action::Rename => "请输入新的远端名称。此修改也会影响 Incus CLI。",
                Action::Address => "修改地址会保留原有证书校验。已打开的控制台继续连接原服务器。",
                Action::Default => {
                    "将修改 Incus CLI 及下次启动 inm 时的默认远端，本次连接保持不变。"
                }
                Action::Remove => {
                    "将从 Incus CLI 配置中移除该远端和本地信任记录。服务器上的虚拟机不会被删除。"
                }
            };
            panel = panel.child(div().text_xs().text_color(theme::dim()).child(hint));
            if form.action == Action::Add {
                panel = panel.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().text_xs().child("远端名称"))
                        .child(field("remote-name", form.name.clone(), "例如 lab", true)),
                );
            }
            if !matches!(form.action, Action::Default | Action::Remove) {
                let value = if form.action == Action::Add
                    && !form.value.is_empty()
                    && !form.value.starts_with("https://")
                {
                    "••••••••".to_owned()
                } else {
                    form.value.clone()
                };
                let placeholder = match form.action {
                    Action::Add => "粘贴令牌或输入 https://主机:端口",
                    Action::Rename => "新名称",
                    _ => "https://主机:端口",
                };
                panel = panel
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xs().child(match form.action {
                                Action::Add => "信任令牌或地址",
                                Action::Rename => "新名称",
                                _ => "服务器地址",
                            }))
                            .child(field("remote-value", value, placeholder, false)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme::dim())
                            .child("Tab 切换输入框  ·  ⌘V / Ctrl+V 替换内容  ·  ⌘⌫ / Ctrl+⌫ 清空"),
                    );
            }
            panel = panel.child(
                div().flex().justify_end().child(
                    button(
                        "remote-save",
                        if form.action == Action::Remove {
                            "确认移除"
                        } else {
                            "确认保存"
                        },
                        form.action == Action::Remove,
                    )
                    .on_click(cx.listener(|s, _, w, cx| s.save_remote(w, cx))),
                ),
            );
        } else {
            panel = panel
                .child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme::dim())
                                .flex_1()
                                .min_w_0()
                                .child("切换只影响当前窗口。配置变更会同步到 Incus CLI。"),
                        )
                        .child(
                            button("reload-remotes", "刷新", false)
                                .on_click(cx.listener(|s, _, w, cx| s.open_remotes(w, cx))),
                        )
                        .child(
                            button("add-remote", "＋ 添加远端", false).on_click(cx.listener(
                                |s, _, _, cx| s.edit_remote(Action::Add, String::new(), cx),
                            )),
                        ),
                )
                .when(
                    self.incus.remotes.is_empty() && m.pending.is_empty(),
                    |panel| {
                        panel.child(
                            div()
                                .py_4()
                                .text_color(theme::dim())
                                .child("暂无可用的 Incus 远端"),
                        )
                    },
                )
                .child(
                    div()
                        .id("remote-rows")
                        .flex()
                        .flex_col()
                        .min_h_0()
                        .overflow_y_scroll()
                        .children(
                            m.pending
                                .iter()
                                .enumerate()
                                .map(|(index, p)| self.pending_row(index, p, cx)),
                        )
                        .children(self.incus.remotes.iter().map(|entry| {
                            let active = self.incus.current_remote == entry.name;
                            let name = entry.name.clone();
                            let badge = |label: &'static str, color| {
                                div()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .px_1p5()
                                    .rounded_md()
                                    .text_color(color)
                                    .bg(theme::tint(color, 0.14))
                                    .child(label)
                            };
                            let mut row = div()
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .py_2()
                                .border_t_1()
                                .border_color(theme::border())
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap_1()
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .child(entry.name.clone()),
                                                )
                                                .when(active, |row| {
                                                    row.child(badge("当前", gpui::rgb(0x70c6fa)))
                                                })
                                                .when(entry.default, |row| {
                                                    row.child(badge("默认", gpui::rgb(0xc1b2ea)))
                                                }),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_xs()
                                                .text_color(theme::dim())
                                                .child(entry.address.clone()),
                                        ),
                                );
                            if !active || self.incus.remote.is_err() {
                                row = row.child(
                                    button(format!("select-{name}"), "切换", false).on_click(
                                        cx.listener(move |s, _, w, cx| {
                                            s.switch_remote(name.clone().into(), w, cx)
                                        }),
                                    ),
                                );
                            }
                            for action in [
                                Action::Default,
                                Action::Rename,
                                Action::Address,
                                Action::Remove,
                            ] {
                                if match action {
                                    Action::Default => entry.default,
                                    Action::Remove => {
                                        active || entry.default || entry.name == "local"
                                    }
                                    Action::Address => {
                                        entry.name == "local"
                                            || entry.address.starts_with("unix://")
                                    }
                                    _ => entry.name == "local",
                                } {
                                    continue;
                                }
                                let name = entry.name.clone();
                                row = row.child(
                                    button(
                                        format!("{}-{name}", action.label()),
                                        action.label(),
                                        action == Action::Remove,
                                    )
                                    .on_click(cx.listener(
                                        move |s, _, _, cx| s.edit_remote(action, name.clone(), cx),
                                    )),
                                );
                            }
                            row
                        })),
                );
        }
        if let Some(e) = &m.error {
            panel = panel.child(div().text_xs().text_color(theme::danger()).child(e.clone()));
        } else if let Some(msg) = &m.notice {
            panel = panel.child(
                div()
                    .text_xs()
                    .text_color(theme::running())
                    .child(msg.clone()),
            );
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
                .bg(theme::tint(theme::bg(), 0.65))
                .child(panel),
        )
    }
}

#[gpui::test]
fn saving_an_unchanged_remote_keeps_history_and_skips_the_cli(cx: &mut gpui::TestAppContext) {
    let (view, cx) = cx.add_window_view(crate::tests::manager);
    cx.update(|w, app| {
        view.update(app, |s, cx| {
            s.incus.remotes[0].address = "https://example.test:8443".into();
            let key = s.vm_key("mock", &s.incus.vms[0].id).unwrap();
            s.nav.activity.favorites.insert(key.clone());
            s.overlay = Overlay::Remotes(Box::default());
            s.edit_remote(Action::Address, "mock".into(), cx);
            s.save_remote(w, cx);
            let Overlay::Remotes(m) = &s.overlay else {
                panic!()
            };
            assert!(!m.busy && m.error.is_none() && m.form.is_none());
            assert!(s.nav.activity.favorites.contains(&key));
        })
    });
}
