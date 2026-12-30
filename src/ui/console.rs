//! The embedded guest screen: the decoded SPICE frame, plus the pointer and
//! keyboard plumbing layered over it.

use super::clipboard::ClipboardCommand;
use gpui::{Context, StatefulInteractiveElement};
use gpui::{
    InteractiveElement, IntoElement, MouseButton as GpuiMouseButton, ParentElement, Styled, div,
    prelude::FluentBuilder, px,
};

use gpui::rgb;

use crate::scancode::{
    SPICE_BUTTON_EXTRA, SPICE_BUTTON_LEFT, SPICE_BUTTON_MIDDLE, SPICE_BUTTON_RIGHT,
    SPICE_BUTTON_SIDE,
};
use crate::{Shortcut, Workspace, theme};

/// Keep both windows in sync, including Back/Forward on five-button mice.
pub(super) const POINTER_BUTTONS: [(GpuiMouseButton, i32); 5] = [
    (GpuiMouseButton::Left, SPICE_BUTTON_LEFT),
    (GpuiMouseButton::Right, SPICE_BUTTON_RIGHT),
    (GpuiMouseButton::Middle, SPICE_BUTTON_MIDDLE),
    (
        GpuiMouseButton::Navigate(gpui::NavigationDirection::Back),
        SPICE_BUTTON_SIDE,
    ),
    (
        GpuiMouseButton::Navigate(gpui::NavigationDirection::Forward),
        SPICE_BUTTON_EXTRA,
    ),
];

impl Workspace {
    pub(crate) fn render_console(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut panes = div()
            .flex()
            .flex_row()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden();
        if let Some(pair) = self.split {
            panes = panes.gap(px(2.)).bg(theme::border());
            for serial in pair {
                let tab = self.tabs.iter().find(|t| t.serial == serial);
                panes = panes.child(self.render_pane(tab, cx));
            }
        } else {
            panes = panes.child(self.render_pane(self.active_tab(), cx));
        }
        panes
            .id("console-surface")
            .track_focus(&self.console_focus)
            .key_context("SpiceConsole")
            .on_key_down(
                cx.listener(|state, event: &gpui::KeyDownEvent, window, cx| {
                    // Escape closes whatever overlay is on top. It has to be
                    // checked here rather than in handle_shortcut, which only ever
                    // runs for Cmd-modified keys — a bare Escape would otherwise
                    // sail past and get typed into the guest instead.
                    if event.keystroke.key == "escape" && state.dismiss_overlay(window) {
                        cx.notify();
                        return;
                    }
                    if matches!(
                        state.overlay,
                        crate::Overlay::None | crate::Overlay::Fullscreen(_)
                    ) && state.bindings.find(&event.keystroke) == Some(Shortcut::Fullscreen)
                    {
                        if !event.is_held {
                            state.toggle_fullscreen(window, cx);
                        }
                        return;
                    }
                    if !matches!(state.overlay, crate::Overlay::None) {
                        return;
                    }
                    if event.keystroke.key == "escape"
                        && let Some(tab) = state.active_tab()
                        && tab.challenge.is_some()
                    {
                        state.answer_certificate(tab.serial, false, cx);
                        return;
                    }
                    state.guest_key_down(event, window, cx, false);
                }),
            )
            .on_key_up(cx.listener(|state, event: &gpui::KeyUpEvent, _, _| {
                state.send_key(&event.keystroke, false);
            }))
    }

    pub(super) fn guest_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
        companion: bool,
    ) {
        if event.keystroke.modifiers.platform {
            let key = &event.keystroke;
            if matches!(key.key.as_str(), "c" | "v")
                && !key.modifiers.shift
                && !key.modifiers.alt
                && !key.modifiers.control
            {
                let command = if key.key == "v" {
                    ClipboardCommand::Paste
                } else {
                    ClipboardCommand::Copy
                };
                if !event.is_held {
                    self.transfer_clipboard(command, window, cx);
                }
                return;
            }
            if !event.is_held && self.rdp_shortcut(key) {
                return;
            }
            if companion {
                if self.bindings.find(key) == Some(Shortcut::Close) && !event.is_held {
                    self.restore_monitor(cx);
                }
            } else if !event.is_held {
                self.handle_shortcut(&event.keystroke, window, cx);
            }
            return;
        }
        // Arm before forwarding the real key. Keep Ctrl down until its
        // physical release and preserve Ctrl+C in terminal applications.
        let key = &event.keystroke;
        if !event.is_held
            && key.modifiers.control
            && !key.modifiers.alt
            && !key.modifiers.shift
            && self.pressed_keys.contains(&0x1d)
            && crate::scancode::scancode_for_host(
                &key.key,
                self.host_layout,
                self.held_modifiers.shift,
            ) == Some(0x2e)
        {
            self.transfer_clipboard(ClipboardCommand::ObserveCopy, window, cx);
        }
        self.send_key(key, true);
    }

    fn render_pane(
        &self,
        tab: Option<&crate::ConsoleTab>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = tab.map(|t| &t.id) == self.active.as_ref();
        let frame = tab.and_then(|t| t.frame.clone());
        let region = tab.and_then(crate::ConsoleTab::screen);
        let has_tab = tab.is_some();
        let connecting = !self.connecting.is_empty();
        let serial = tab.map_or(0, |t| t.serial);
        let waiting = tab
            .filter(|t| active && frame.is_none() && matches!(t.id, crate::Resource::Incus { .. }));
        let screen = div()
            .debug_selector(move || format!("screen-{serial}"))
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(rgb(0x000000))
            .overflow_hidden()
            .relative()
            .child({
                // Records where the console ended up so mouse events can be
                // mapped to guest space.
                let slot = active.then(|| self.console_layout.clone());
                let frame_size = tab.and_then(crate::ConsoleTab::frame_size);
                let fixed = tab.and_then(|tab| tab.fullscreen_size);
                let hidpi = tab.is_some_and(|t| t.hidpi);
                let resize = tab
                    .and_then(|t| t.rdp.as_ref())
                    .and_then(|c| c.resize.clone());
                gpui::canvas(
                    move |bounds, window, _| {
                        if let Some(slot) = slot {
                            slot.set(Some(crate::ConsoleLayout {
                                bounds,
                                serial,
                                frame_size,
                                screen: region,
                            }));
                        }
                        if let Some(resize) = resize {
                            let scale = if hidpi { window.scale_factor() } else { 1. };
                            let size = fixed
                                .map(crate::rdp_session::Display::standard)
                                .or_else(|| crate::rdp_session::Display::fit(bounds.size, scale));
                            resize.send_if_modified(|previous| {
                                if *previous == size {
                                    return false;
                                }
                                *previous = size;
                                true
                            });
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full()
            })
            .when_some(frame.zip(region), |el, (frame, region)| {
                el.child(region.image(frame))
            })
            .when(active, |el| el.children(self.render_direct_state(cx)))
            .when_some(waiting, |el, t| {
                let pending = self.connecting.iter().find(|p| p.id == t.id);
                let el = el
                    .flex_col()
                    .gap_3()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(theme::dim());
                if let Some(pending) = pending {
                    let attempt = pending.serial;
                    el.child("正在连接…").child(
                        super::remotes::button("incus-cancel-resume", "取消", false).on_click(
                            cx.listener(move |s, _, _, cx| {
                                s.cancel_pending(attempt);
                                cx.notify();
                            }),
                        ),
                    )
                } else if t.restored {
                    el.child(t.id.detail())
                        .child("上次工作区 · 尚未连接")
                        .child(
                            super::remotes::button("incus-resume", "连接", false).on_click(
                                cx.listener(move |s, _, w, cx| {
                                    if s.active_tab().is_some_and(|t| t.serial == serial) {
                                        s.connect_restored_incus(w, cx);
                                    }
                                }),
                            ),
                        )
                } else {
                    el.child("等待控制台画面…")
                }
            })
            .when(
                !active && tab.is_some_and(|t| t.frame.is_none() || t.challenge.is_some()),
                |el| {
                    let label = match tab {
                        Some(t) if t.challenge.is_some() => "等待确认证书",
                        Some(t) if t.restored => "尚未连接",
                        Some(t) if t.disconnected.is_some() => "连接已断开",
                        _ => "正在连接…",
                    };
                    el.child(
                        div()
                            .absolute()
                            .size_full()
                            .bg(theme::bg())
                            .flex()
                            .justify_center()
                            .items_center()
                            .text_sm()
                            .text_color(theme::dim())
                            .child(format!("{label} · 点击切换")),
                    )
                },
            )
            .when(!has_tab, |el| {
                el.child(
                    div()
                        .absolute()
                        .size_full()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .items_center()
                        .justify_center()
                        .child(div().text_color(theme::dim()).child(if connecting {
                            "正在连接…"
                        } else {
                            "从左侧选择连接，或快速打开桌面"
                        }))
                        .when(!connecting, |el| {
                            el.child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .mt_2()
                                    .items_center()
                                    .flex_wrap()
                                    .justify_center()
                                    .child(
                                        super::remotes::button("start-search", "快速跳转", false)
                                            .flex()
                                            .gap_2()
                                            .px_3()
                                            .py_2()
                                            .text_sm()
                                            .bg(theme::selected())
                                            .child(self.bindings.label(Shortcut::Palette))
                                            .on_click(
                                                cx.listener(|s, _, w, cx| s.open_palette(w, cx)),
                                            ),
                                    )
                                    .child(
                                        super::remotes::button(
                                            "start-incus",
                                            "管理 Incus 远端",
                                            false,
                                        )
                                        .px_3()
                                        .py_2()
                                        .text_sm()
                                        .bg(theme::panel())
                                        .text_color(theme::text())
                                        .on_click(cx.listener(|s, _, w, cx| s.open_remotes(w, cx))),
                                    )
                                    .child(
                                        super::remotes::button("start-rdp", "新建 RDP", false)
                                            .flex()
                                            .gap_2()
                                            .px_3()
                                            .py_2()
                                            .text_sm()
                                            .bg(theme::panel())
                                            .text_color(theme::text())
                                            .when(
                                                self.nav.source != crate::navigation::Source::Vnc,
                                                |el| el.child(self.bindings.label(Shortcut::New)),
                                            )
                                            .on_click(cx.listener(|s, _, w, cx| {
                                                s.open_rdp(None, None, w, cx)
                                            })),
                                    )
                                    .child(
                                        super::remotes::button("start-vnc", "新建 VNC", false)
                                            .flex()
                                            .gap_2()
                                            .px_3()
                                            .py_2()
                                            .text_sm()
                                            .bg(theme::panel())
                                            .text_color(theme::text())
                                            .when(
                                                self.nav.source == crate::navigation::Source::Vnc,
                                                |el| el.child(self.bindings.label(Shortcut::New)),
                                            )
                                            .on_click(
                                                cx.listener(|s, _, w, cx| s.open_vnc(None, w, cx)),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .mt_2()
                                    .text_xs()
                                    .text_color(theme::faint())
                                    .child(format!(
                                        "{} 搜索  ·  {} 侧栏  ·  ⌘1…9 切换  ·  ⌘, 快捷键",
                                        self.bindings.label(Shortcut::Search),
                                        self.bindings.label(Shortcut::Sidebar)
                                    )),
                            )
                        }),
                )
            })
            .when(active, |el| {
                el.on_mouse_move(cx.listener(|state, event: &gpui::MouseMoveEvent, w, cx| {
                    if state.fullscreen.active && state.reveal_toolbar(event, w, cx) {
                        return;
                    }
                    state.send_mouse_motion(event.position);
                }))
                .on_scroll_wheel(cx.listener(|state, event: &gpui::ScrollWheelEvent, _, _| {
                    if state.send_mouse_motion(event.position) {
                        state.send_mouse_scroll(event);
                    }
                }))
                // gpui does not capture the pointer on press and only fires
                // on_mouse_up while the cursor is still inside, so each button also
                // needs the "released elsewhere" case — otherwise dragging out of
                // the console leaves it held down in the guest.
                .map(|el| {
                    POINTER_BUTTONS
                        .into_iter()
                        .fold(el, |el, (gpui_button, spice_button)| {
                            el.on_mouse_down(
                                gpui_button,
                                cx.listener(
                                    move |state, event: &gpui::MouseDownEvent, window, _| {
                                        if state.send_mouse_motion(event.position) {
                                            window.focus(&state.console_focus);
                                            state.send_mouse_button(spice_button, true);
                                        }
                                    },
                                ),
                            )
                            .on_mouse_up(
                                gpui_button,
                                cx.listener(move |state, event: &gpui::MouseUpEvent, _, _| {
                                    // A coalesced drag may end past the last mouse-move.
                                    if state.pressed_buttons.contains(&spice_button)
                                        && state.active_tab().is_some_and(|t| {
                                            !matches!(t.id, crate::Resource::Incus { .. })
                                        })
                                    {
                                        state.send_mouse_motion(event.position);
                                    }
                                    state.send_mouse_button(spice_button, false);
                                }),
                            )
                            .on_mouse_up_out(
                                gpui_button,
                                cx.listener(move |state, _, _, _| {
                                    state.send_mouse_button(spice_button, false);
                                }),
                            )
                        })
                })
            })
            // The first click on the other desktop changes focus only.
            .when(!active, |el| {
                el.cursor_pointer().on_mouse_down(
                    GpuiMouseButton::Left,
                    cx.listener(move |s, _, w, cx| s.focus_pane(serial, w, cx)),
                )
            });
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .when_some(tab.filter(|_| self.split.is_some()), |el, t| {
                el.child(
                    div()
                        .id(("pane", serial))
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .h(px(26.))
                        .flex_shrink_0()
                        .cursor_pointer()
                        .text_xs()
                        .bg(if active {
                            theme::selected()
                        } else {
                            theme::panel()
                        })
                        .border_b_1()
                        .border_color(if active {
                            theme::accent()
                        } else {
                            theme::border()
                        })
                        .child(
                            div()
                                .text_color(if active {
                                    theme::accent()
                                } else {
                                    theme::dim()
                                })
                                .child(if active { "● 当前" } else { "○ 切换" }),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_color(theme::text())
                                .child(t.id.name()),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(theme::faint())
                                .child(t.id.group()),
                        )
                        .on_mouse_move(cx.listener(|s, e, w, cx| {
                            if s.fullscreen.active {
                                s.reveal_toolbar(e, w, cx);
                            }
                        }))
                        .on_mouse_down(
                            GpuiMouseButton::Left,
                            cx.listener(move |s, _, w, cx| s.focus_pane(serial, w, cx)),
                        ),
                )
            })
            .child(screen)
    }

    fn focus_pane(&mut self, serial: u64, window: &mut gpui::Window, cx: &mut Context<Self>) {
        if matches!(self.overlay, crate::Overlay::None)
            && self.pressed_buttons.is_empty()
            && self.split.is_some_and(|p| p.contains(&serial))
            && let Some(id) = self
                .tabs
                .iter()
                .find(|t| t.serial == serial)
                .map(|t| t.id.clone())
        {
            self.focus_tab(&id, window, cx);
        }
    }
}
