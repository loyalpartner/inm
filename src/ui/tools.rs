//! Session diagnostics and keyboard settings share a focus boundary. No
//! captured shortcut, including a rejected combination, reaches the guest.
use super::remotes::button;
use crate::{
    Overlay, Resource, Workspace,
    audio::AudioStatus,
    diagnostics::elapsed,
    shortcuts::{ACTIONS, Action, Bindings},
    theme,
};
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled,
    Window, div, prelude::FluentBuilder, px, relative,
};
use std::path::PathBuf;

pub(crate) struct Tools {
    pub(super) settings: bool,
    draft: Bindings,
    capture: Option<Action>,
    error: Option<String>,
}

impl Workspace {
    fn shortcuts_path(&self) -> Option<PathBuf> {
        self.rdp
            .profiles_path()
            .map(|p| p.with_file_name("shortcuts.json"))
    }
    pub(crate) fn load_bindings(&mut self) {
        if let Some(path) = self.shortcuts_path() {
            match Bindings::load(&path) {
                Ok(keys) => self.bindings = keys,
                Err(reason) => self.report_error(format!("已使用默认快捷键 · {reason}")),
            }
        }
    }
    pub(crate) fn open_tools(&mut self, settings: bool, w: &mut Window, cx: &mut Context<Self>) {
        self.release_input();
        self.overlay = Overlay::Tools(Box::new(Tools {
            settings,
            draft: self.bindings.clone(),
            capture: None,
            error: None,
        }));
        w.focus(&self.remote_focus);
        cx.notify();
    }
    fn tools_key(&mut self, event: &gpui::KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        let Overlay::Tools(form) = &mut self.overlay else {
            return;
        };
        if event.is_held {
            return;
        }
        let key = &event.keystroke;
        if key.key == "escape" {
            if form.capture.take().is_none() {
                self.dismiss_overlay(w);
            } else {
                form.error = None;
            }
        } else if let Some(action) = form.capture {
            form.error = form.draft.assign(action, key).err();
            if form.error.is_none() {
                form.capture = None;
            }
        } else if !form.settings && self.bindings.find(key) == Some(Action::Diagnostics) {
            self.dismiss_overlay(w);
        }
        cx.notify();
    }
    fn save_bindings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let path = self.shortcuts_path();
        let Overlay::Tools(form) = &mut self.overlay else {
            return;
        };
        if form.capture.is_some() {
            form.error = Some("请完成录入，或按 Esc 取消录入".into());
            cx.notify();
            return;
        }
        let result = path
            .ok_or_else(|| "无法定位快捷键配置目录".to_string())
            .and_then(|p| form.draft.save(&p, &self.bindings));
        match result {
            Ok(()) => {
                self.bindings = form.draft.clone();
                self.dismiss_overlay(w);
                self.report_notice("快捷键已保存", crate::NOTICE_LIFETIME, w, cx);
            }
            Err(e) => form.error = Some(e),
        }
        cx.notify();
    }
    fn render_settings(&self, form: &Tools, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .min_h_0()
            .child(
                div()
                    .text_xs()
                    .text_color(theme::dim())
                    .child("点击组合键重新录入  ·  Esc 取消  ·  ⌘, 打开设置"),
            )
            .child(
                div().id("key-list").min_h_0().overflow_y_scroll().children(
                    ACTIONS
                        .iter()
                        .enumerate()
                        .map(|(index, &(action, name, _))| {
                            let capture = form.capture == Some(action);
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .py_1()
                                .child(name)
                                .child(
                                    div()
                                        .id(("binding", index))
                                        .debug_selector(move || format!("binding-{index}"))
                                        .cursor_pointer()
                                        .px_3()
                                        .py_1()
                                        .rounded_md()
                                        .min_w(px(108.))
                                        .text_center()
                                        .text_xs()
                                        .bg(if capture {
                                            theme::selected()
                                        } else {
                                            theme::bg()
                                        })
                                        .text_color(if capture {
                                            theme::accent()
                                        } else {
                                            theme::text()
                                        })
                                        .hover(|el| el.bg(theme::selected()))
                                        .child(if capture {
                                            "请按组合键…".to_string()
                                        } else {
                                            form.draft.label(action)
                                        })
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            if let Overlay::Tools(t) = &mut s.overlay {
                                                t.capture = Some(action);
                                                t.error = None;
                                                cx.notify();
                                            }
                                        })),
                                )
                        }),
                ),
            )
            .when_some(form.error.clone(), |el, msg| {
                el.child(div().text_xs().text_color(theme::danger()).child(msg))
            })
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .justify_between()
                    .items_center()
                    .pt_2()
                    .border_t_1()
                    .border_color(theme::border())
                    .child(
                        button("keys-reset", "恢复默认", false).on_click(cx.listener(
                            |s, _, _, cx| {
                                if let Overlay::Tools(t) = &mut s.overlay {
                                    t.capture = None;
                                    t.error = None;
                                    t.draft = Bindings::default();
                                    cx.notify();
                                }
                            },
                        )),
                    )
                    .child(
                        button("keys-save", "保存快捷键", false)
                            .bg(theme::selected())
                            .on_click(cx.listener(|s, _, w, cx| s.save_bindings(w, cx))),
                    ),
            )
    }

    fn render_diagnostics(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = self.active_tab();
        let mut body = div().flex().flex_col().min_h_0().gap_3();
        if let Some(t) = tab {
            let protocol = t.id.protocol();
            let status = t.handle.audio.status();
            let size = t
                .frame_size()
                .map_or_else(|| "—".into(), |(w, h)| format!("{w} × {h}"));
            let vnc = matches!(t.id, Resource::Vnc(_));
            let hint = match status {
                _ if vnc => None,
                AudioStatus::Idle if protocol == "SPICE" => {
                    Some("若来宾正在播放，请检查虚拟声卡驱动及默认输出设备。")
                }
                AudioStatus::NoChannel => {
                    Some("未检测到 SPICE 播放通道，请检查虚拟声卡和 SPICE 配置。")
                }
                AudioStatus::Disabled => Some("在连接配置中选择「在本机播放」并重新连接。"),
                AudioStatus::Silence => Some("接收的数据全为零，请检查远端应用的音量。"),
                _ => None,
            };
            body = body
                .when_some(t.handle.peer.get(), |el, ip| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(theme::dim())
                            .child(format!("选用地址  {ip}")),
                    )
                })
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .px_2()
                                .py_1()
                                .text_xs()
                                .rounded_md()
                                .bg(theme::selected())
                                .text_color(theme::accent())
                                .child(format!("{protocol}  #{}", t.serial)),
                        )
                        .child(div().flex_1().truncate().child(t.id.name()))
                        .child(
                            div()
                                .text_xs()
                                .text_color(if t.frame.is_some() {
                                    theme::running()
                                } else {
                                    theme::dim()
                                })
                                .child(t.phase()),
                        ),
                )
                .child(
                    div().flex().gap_2().children(
                        ["画面更新", "往返延迟", "估计带宽"]
                            .into_iter()
                            .zip(t.metrics())
                            .map(|(title, value)| {
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .flex_1()
                                    .min_w_0()
                                    .bg(theme::bg())
                                    .rounded_md()
                                    .px_3()
                                    .py_2()
                                    .child(div().text_xs().text_color(theme::dim()).child(title))
                                    .child(div().text_base().truncate().child(value))
                            }),
                    ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::dim())
                        .child("— 表示当前会话未提供该指标，静止桌面的帧率可为 0。"),
                )
                .when(t.frame.is_some(), |el| {
                    el.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .child(div().flex_1().truncate().child(format!(
                                "{}  ·  {}  ·  {}",
                                elapsed(t.started.elapsed()),
                                size,
                                if vnc {
                                    "无音频通道"
                                } else {
                                    status.label()
                                }
                            )))
                            .when(!vnc && !status.unavailable(), |row| {
                                row.child(self.audio_button(t, cx))
                            }),
                    )
                    .when_some(hint, |el, hint| {
                        el.child(div().text_xs().text_color(theme::dim()).child(hint))
                    })
                });
        } else {
            body = body.child(
                div()
                    .py_3()
                    .text_color(theme::dim())
                    .child("选择一个控制台标签查看实时指标"),
            );
        }
        body.child(
            div()
                .flex()
                .justify_between()
                .pt_3()
                .border_t_1()
                .border_color(theme::border())
                .text_xs()
                .child("连接日志")
                .child(
                    div()
                        .text_color(theme::faint())
                        .child("本窗口最近 64 条 · 仅保存在内存"),
                ),
        )
        .child(
            div()
                .id("session-history")
                .max_h(px(210.))
                .min_h_0()
                .overflow_y_scroll()
                .when(self.history.recent().next().is_none(), |el| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(theme::faint())
                            .child("暂无连接事件"),
                    )
                })
                .children(self.history.recent().map(|e| {
                    div()
                        .flex()
                        .gap_3()
                        .py_1()
                        .text_xs()
                        .child(
                            div()
                                .w(px(78.))
                                .text_color(theme::faint())
                                .child(format!("{} 前", elapsed(e.at.elapsed()))),
                        )
                        .child(
                            div()
                                .w(px(87.))
                                .text_color(theme::dim())
                                .child(format!("{} #{}", e.protocol, e.serial)),
                        )
                        .child(div().truncate().child(e.text))
                })),
        )
    }

    pub(crate) fn render_tools(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let Overlay::Tools(t) = &self.overlay else {
            return None;
        };
        let settings = t.settings;
        let panel =
            div()
                .id("tools-panel")
                .debug_selector(|| "tools-panel".into())
                .track_focus(&self.remote_focus)
                .on_key_down(cx.listener(|s, e: &gpui::KeyDownEvent, w, cx| s.tools_key(e, w, cx)))
                .flex()
                .flex_col()
                .w(px(510.))
                .max_w(relative(0.94))
                .max_h(relative(0.9))
                .p_5()
                .gap_3()
                .rounded_lg()
                .bg(theme::panel())
                .border_1()
                .border_color(theme::border())
                .shadow_lg()
                .text_sm()
                .text_color(theme::text())
                .child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .justify_between()
                        .child(div().flex().gap_1().children(
                            [(false, "会话诊断"), (true, "快捷键")].into_iter().map(
                                |(page, label)| {
                                    button(
                                        if page { "tools-keys" } else { "tools-info" },
                                        label,
                                        false,
                                    )
                                    .when(page == settings, |el| el.bg(theme::selected()))
                                    .when(page != settings, |el| el.text_color(theme::dim()))
                                    .on_click(cx.listener(
                                        move |s, _, _, cx| {
                                            if let Overlay::Tools(t) = &mut s.overlay {
                                                t.settings = page;
                                                t.capture = None;
                                                t.error = None;
                                                cx.notify();
                                            }
                                        },
                                    ))
                                },
                            ),
                        ))
                        .child(button("tools-close", "关闭", false).on_click(cx.listener(
                            |s, _, w, cx| {
                                s.dismiss_overlay(w);
                                cx.notify();
                            },
                        ))),
                )
                .when(settings, |el| el.child(self.render_settings(t, cx)))
                .when(!settings, |el| el.child(self.render_diagnostics(cx)));
        Some(
            div()
                .absolute()
                .size_full()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::rgba(0x00000077))
                .child(panel),
        )
    }
}
