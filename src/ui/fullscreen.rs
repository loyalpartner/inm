//! Native fullscreen with controls that never participate in console layout.
use crate::{Overlay, Screenshot, Severity, Workspace, theme};
use gpui::{
    Context, InteractiveElement, IntoElement, MouseButton, MouseMoveEvent, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Task, Window, div, prelude::FluentBuilder,
    px, relative,
};
use std::time::Duration;

#[derive(Default)]
pub(crate) struct Fullscreen {
    pub active: bool,
    pub visible: bool,
    hide_task: Option<Task<()>>,
}

impl Fullscreen {
    pub fn hide(&mut self) {
        self.visible = false;
        self.hide_task = None;
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum FullscreenMenu {
    Tabs,
    Size(u64),
}

fn action(
    id: impl Into<SharedString>,
    title: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    button(id).child(title.into())
}

fn button(id: impl Into<SharedString>) -> gpui::Stateful<gpui::Div> {
    let id = id.into();
    div()
        .debug_selector(|| id.to_string())
        .id(id)
        .flex_shrink_0()
        .cursor_pointer()
        .rounded_md()
        .px_2()
        .py_1p5()
        .text_xs()
        .text_color(theme::text())
        .hover(|s| s.bg(theme::selected()))
}

fn divider() -> impl IntoElement {
    div()
        .flex_shrink_0()
        .w(px(1.))
        .h(px(16.))
        .bg(theme::border())
}

impl Workspace {
    pub(crate) fn toggle_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.overlay, Overlay::Fullscreen(_)) {
            self.dismiss_overlay(window);
        }
        self.release_input();
        window.focus(&self.console_focus);
        window.toggle_fullscreen();
        cx.notify();
    }

    // The OS can enter/leave fullscreen via its own window controls. Show
    // normal navigation whenever there is no session, including after Cmd+W.
    pub(crate) fn sync_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = window.is_fullscreen() && self.active_tab().is_some();
        if let Overlay::Fullscreen(FullscreenMenu::Size(serial)) = self.overlay
            && !self
                .active_tab()
                .is_some_and(|tab| tab.serial == serial && tab.can_resize())
        {
            self.dismiss_overlay(window);
        }
        if active == self.fullscreen.active {
            return;
        }
        self.fullscreen.active = active;
        self.release_input();
        if active {
            if matches!(
                self.overlay,
                Overlay::ContextMenu { .. }
                    | Overlay::ProfileMenu { .. }
                    | Overlay::RemoteSwitcher(_)
            ) {
                self.dismiss_overlay(window);
            }
            if matches!(self.overlay, Overlay::None) {
                window.focus(&self.console_focus);
            }
            self.show_toolbar(cx);
        } else {
            if matches!(self.overlay, Overlay::Fullscreen(_)) {
                self.dismiss_overlay(window);
            }
            self.fullscreen.hide();
            for tab in &mut self.tabs {
                tab.fullscreen_size = None;
            }
            self.reveal_tab = true;
        }
    }

    fn hide_toolbar_later(&mut self, delay: Duration, cx: &mut Context<Self>) {
        self.fullscreen.hide_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |s, cx| {
                if !matches!(s.overlay, Overlay::Fullscreen(_)) {
                    s.fullscreen.hide();
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    fn show_toolbar(&mut self, cx: &mut Context<Self>) {
        self.fullscreen.visible = true;
        self.hide_toolbar_later(Duration::from_secs(2), cx);
    }

    pub(crate) fn toggle_toolbar(&mut self, cx: &mut Context<Self>) {
        if self.fullscreen.visible {
            self.fullscreen.hide();
        } else {
            self.show_toolbar(cx);
        }
        cx.notify();
    }

    pub(super) fn reveal_toolbar(
        &mut self,
        event: &MouseMoveEvent,
        w: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.pressed_button.is_some()
            || !self.pressed_buttons.is_empty()
            || !matches!(self.overlay, Overlay::None)
        {
            return false;
        }
        let center = w.viewport_size().width / 2.;
        if event.position.y <= px(10.) && (event.position.x - center).abs() <= px(125.) {
            if !self.fullscreen.visible {
                self.show_toolbar(cx);
                cx.notify();
            }
            return true;
        }
        false
    }

    fn toggle_fullscreen_menu(&mut self, menu: FullscreenMenu, cx: &mut Context<Self>) {
        self.release_input();
        if matches!(self.overlay, Overlay::Fullscreen(current) if current == menu) {
            self.overlay = Overlay::None;
            self.show_toolbar(cx);
        } else {
            self.overlay = Overlay::Fullscreen(menu);
            self.fullscreen.hide_task = None;
        }
        cx.notify();
    }

    fn fullscreen_menu(
        &self,
        menu: FullscreenMenu,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let list = div()
            .id("fullscreen-menu")
            .occlude()
            .flex()
            .flex_col()
            .p_1()
            .gap_0p5()
            .rounded_lg()
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border())
            .shadow_lg()
            .max_w(relative(0.94))
            .max_h(window.viewport_size().height * 0.65)
            .overflow_y_scroll();
        match menu {
            FullscreenMenu::Tabs => list.children(self.tabs.iter().map(|tab| {
                let serial = tab.serial;
                let selected = self.active.as_ref() == Some(&tab.id);
                button(format!("fullscreen-tab-{serial}"))
                    .child(div().min_w_0().truncate().child(tab.id.name()))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .max_w(px(420.))
                    .truncate()
                    .when(selected, |el| {
                        el.bg(theme::selected()).text_color(theme::accent())
                    })
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(theme::dim())
                            .child(tab.id.detail()),
                    )
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.dismiss_overlay(w);
                        if let Some(tab) = s.tabs.iter().find(|t| t.serial == serial) {
                            s.focus_tab(&tab.id.clone(), w, cx);
                        }
                        cx.notify();
                    }))
            })),
            FullscreenMenu::Size(serial) => {
                let current = self.active_tab().and_then(|t| t.fullscreen_size);
                let hd = self.active_tab().is_some_and(|t| t.hidpi);
                list.children(
                    [
                        ("auto", "跟随窗口", None),
                        ("hd", "跟随窗口 · 高清", None),
                        ("720", "1280 × 720", Some((1280, 720))),
                        ("1080", "1920 × 1080", Some((1920, 1080))),
                        ("1440", "2560 × 1440", Some((2560, 1440))),
                    ]
                    .into_iter()
                    .map(|(id, label, size)| {
                        action(format!("fullscreen-size-{id}"), label)
                            .when(
                                current == size && (size.is_some() || hd == (id == "hd")),
                                |el| el.bg(theme::selected()).text_color(theme::accent()),
                            )
                            .on_click(cx.listener(move |s, _, w, cx| {
                                if let Some(tab) = s.active_tab_mut()
                                    && tab.serial == serial
                                    && tab.can_resize()
                                {
                                    tab.fullscreen_size = size;
                                    if size.is_none() {
                                        tab.hidpi = id == "hd";
                                    }
                                }
                                s.dismiss_overlay(w);
                                cx.notify();
                            }))
                    }),
                )
            }
        }
    }

    pub(crate) fn render_fullscreen(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tab = self.active_tab().unwrap();
        let serial = tab.serial;
        let width = window.viewport_size().width;
        let ready = tab.frame.is_some() && tab.challenge.is_none();
        let menu = match self.overlay {
            Overlay::Fullscreen(menu) => Some(menu),
            _ => None,
        };
        let visible =
            self.fullscreen.visible && (menu.is_some() || matches!(self.overlay, Overlay::None));
        let message =
            self.messages.iter().rev().find(|m| {
                m.severity == Severity::Notice || (visible && m.severity == Severity::Error)
            });
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .when(menu.is_some(), |el| {
                el.child(div().absolute().size_full().occlude().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|s, _, w, cx| {
                        s.dismiss_overlay(w);
                        cx.notify();
                    }),
                ))
            })
            .when(visible, |el| {
                let bar = div()
                    .id("fullscreen-toolbar")
                    .debug_selector(|| "fullscreen-toolbar".into())
                    .occlude()
                    .flex()
                    .items_center()
                    .gap_1()
                    .p_1()
                    .max_w(relative(0.98))
                    .rounded_lg()
                    .shadow_lg()
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::tint(theme::bg(), 0.97))
                    .on_hover(cx.listener(|s, hovered: &bool, _, cx| {
                        if *hovered {
                            s.fullscreen.hide_task = None;
                        } else if matches!(s.overlay, Overlay::None) {
                            s.hide_toolbar_later(Duration::from_millis(650), cx);
                        }
                    }))
                    .child(
                        button("fullscreen-tabs")
                            .flex()
                            .items_center()
                            .gap_1()
                            .flex_shrink()
                            .min_w_0()
                            .max_w(px(176.))
                            .child(div().min_w_0().truncate().child(if width < px(540.) {
                                SharedString::from("会话")
                            } else {
                                tab.id.name()
                            }))
                            .child(div().flex_shrink_0().child("▾"))
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.toggle_fullscreen_menu(FullscreenMenu::Tabs, cx)
                            })),
                    )
                    .when(self.tabs.len() >= 2 && width >= px(640.), |bar| {
                        bar.child(
                            action(
                                "fullscreen-split",
                                if self.split.is_some() {
                                    "合并"
                                } else {
                                    "分屏"
                                },
                            )
                            .on_click(cx.listener(|s, _, w, cx| s.toggle_split(w, cx))),
                        )
                    })
                    .when(ready && width >= px(450.), |bar| {
                        let (width, height) = tab.frame_size().unwrap();
                        let label = format!("{width} × {height}");
                        if tab.dual_ready() {
                            bar.child(self.monitor_controls(tab, cx))
                        } else if tab.can_resize() {
                            bar.child(
                                action("fullscreen-size", format!("{label}  ▾"))
                                    .text_color(theme::dim())
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.toggle_fullscreen_menu(FullscreenMenu::Size(serial), cx)
                                    })),
                            )
                        } else {
                            bar.child(div().text_xs().px_2().text_color(theme::dim()).child(label))
                        }
                    })
                    .when(
                        ready
                            && tab.rdp.is_some()
                            && width >= px(if tab.dual_ready() { 1160. } else { 1000. }),
                        |bar| {
                            // Keep click targets stationary as readings change.
                            bar.child(
                                div()
                                    .w(px(244.))
                                    .truncate()
                                    .text_center()
                                    .text_xs()
                                    .px_2()
                                    .text_color(theme::dim())
                                    .child(tab.quality.label()),
                            )
                        },
                    )
                    .when(
                        ready && !matches!(tab.id, crate::Resource::Vnc(_)) && width >= px(380.),
                        |bar| {
                            bar.when(
                                width >= px(if tab.dual_ready() { 1260. } else { 1100. }),
                                |bar| {
                                    bar.child(
                                        div()
                                            .text_xs()
                                            .text_color(theme::dim())
                                            .child(tab.handle.audio.status().label()),
                                    )
                                },
                            )
                            .child(self.audio_button(tab, cx))
                        },
                    )
                    .when(ready && width >= px(240.), |bar| {
                        bar.child(divider())
                            .child(
                                action(
                                    "fullscreen-copy",
                                    if self.screenshot_task == Some(Screenshot::Copy) {
                                        "复制中…"
                                    } else {
                                        "截图复制"
                                    },
                                )
                                .on_click(cx.listener(
                                    |s, _, w, cx| {
                                        s.dismiss_overlay(w);
                                        s.screenshot(Screenshot::Copy, w, cx)
                                    },
                                )),
                            )
                            .when(
                                width >= px(if tab.dual_ready() { 830. } else { 650. }),
                                |bar| {
                                    bar.child(action("fullscreen-save", "另存为…").on_click(
                                        cx.listener(|s, _, w, cx| {
                                            s.dismiss_overlay(w);
                                            s.screenshot(Screenshot::Save, w, cx)
                                        }),
                                    ))
                                },
                            )
                            .when(
                                width >= px(if tab.dual_ready() { 640. } else { 400. }),
                                |bar| {
                                    bar.child(action("fullscreen-cad", "Ctrl+Alt+Del").on_click(
                                        cx.listener(|s, _, w, cx| {
                                            s.dismiss_overlay(w);
                                            s.send_ctrl_alt_del();
                                            cx.notify();
                                        }),
                                    ))
                                },
                            )
                    })
                    .when(
                        width >= px(if tab.dual_ready() { 1030. } else { 880. }),
                        |bar| {
                            bar.child(
                                action("fullscreen-tools", "诊断").on_click(
                                    cx.listener(|s, _, w, cx| s.open_tools(false, w, cx)),
                                ),
                            )
                        },
                    )
                    .child(divider())
                    .child(
                        action("fullscreen-exit", "退出全屏")
                            .text_color(theme::accent())
                            .on_click(cx.listener(|s, _, w, cx| s.toggle_fullscreen(w, cx))),
                    );
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .w_full()
                        .pt_2()
                        .gap_1()
                        .child(bar)
                        .when_some(menu, |el, menu| {
                            el.child(self.fullscreen_menu(menu, window, cx))
                        }),
                )
            })
            .when_some(message, |el, message| {
                el.child(
                    div()
                        .absolute()
                        .bottom_5()
                        .max_w(relative(0.9))
                        .truncate()
                        .rounded_lg()
                        .bg(theme::panel())
                        .px_3()
                        .py_2()
                        .text_xs()
                        .text_color(if message.severity == Severity::Error {
                            theme::danger()
                        } else {
                            theme::text()
                        })
                        .child(message.text.clone()),
                )
            })
    }
}
