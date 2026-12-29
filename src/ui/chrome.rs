//! The persistent window furniture: the sidebar's project tree, the tab bar
//! that doubles as the titlebar, and the status strip along the bottom.

use crate::Screenshot;
use gpui::{AppContext, Context};
use gpui::{
    InteractiveElement, IntoElement, MouseButton as GpuiMouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use gpui::rgb;

use super::{element_id, status_dot};
use crate::{Overlay, PowerAction, Severity, Workspace, theme, toggle_collapsed};

#[derive(Clone)]
struct TabDrag {
    serial: u64,
    name: SharedString,
}

impl gpui::Render for TabDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .rounded_md()
            .px_3()
            .py_1()
            .bg(theme::selected())
            .text_sm()
            .text_color(theme::text())
            .child(self.name.clone())
    }
}

impl Workspace {
    pub(crate) fn render_sidebar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let total = self.incus.vms.len();
        let filtering = !self.filter.is_empty();

        div()
            .flex()
            .flex_col()
            .w(px(232.0))
            // Without this the console image's intrinsic width (the guest
            // resolution) squeezes the sidebar, which also shifts the
            // console's bounds away from where it paints.
            .flex_shrink_0()
            .h_full()
            .bg(theme::panel())
            .border_r_1()
            .border_color(theme::border())
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .items_center()
                    .px_3()
                    .pt_3()
                    .flex_shrink_0()
                    .child(
                        div()
                            .id("remote-switcher-toggle")
                            .cursor_pointer()
                            .text_xs()
                            .text_color(theme::dim())
                            .hover(|s| s.text_color(theme::text()))
                            .min_w_0().truncate().child(format!("Incus · {} ▾", self.incus.current_remote))
                            .on_click(cx.listener(|state, _, _, cx| {
                                state.release_input();
                                state.overlay = match state.overlay {
                                    Overlay::RemoteSwitcher => Overlay::None,
                                    _ => Overlay::RemoteSwitcher,
                                };
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("refresh")
                            .cursor_pointer()
                            .px_1()
                            .rounded_md()
                            .text_xs()
                            .text_color(theme::dim())
                            .hover(|s| s.bg(theme::hover()).text_color(theme::text()))
                            .child(format!("{total} 台 ⟳"))
                            .on_click(cx.listener(|state, _, window, cx| {
                                state.refresh(window, cx);
                            })),
                    ),
            )
            .child(
                // Filter box
                div()
                    .id("filter")
                    .track_focus(&self.filter_focus)
                    .key_context("Filter")
                    .on_key_down(cx.listener(|state, event: &gpui::KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape" && state.dismiss_overlay(window) {
                            cx.notify();
                            return;
                        }
                        if !matches!(state.overlay, Overlay::None) || state.handle_shortcut(&event.keystroke, window, cx) {
                            return;
                        }
                        state.handle_filter_key(&event.keystroke, cx);
                    }))
                    .mx_2()
                    .my_2()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(theme::bg())
                    .border_1()
                    .border_color(if self.filter_focus.is_focused(window) {
                        theme::accent()
                    } else {
                        theme::border()
                    })
                    .text_xs()
                    .text_color(if filtering { theme::text() } else { theme::faint() })
                    .cursor_pointer()
                    .child(if filtering {
                        self.filter.clone()
                    } else {
                        "搜索  ⌘F".to_string()
                    }),
            )
            .child(
                div()
                    .id("vm-tree")
                    .flex()
                    .flex_col()
                    .pb_2()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(self.messages.iter().filter(|m| m.severity == Severity::ListError).map(|m| {
                        div().px_3().py_1().text_xs().text_color(theme::danger()).child(m.text.clone())
                    }))
                    .children(self.incus.grouped.iter().map(|(project, vms)| {
                        // A search implicitly expands, otherwise hits stay hidden.
                        let collapsed = !filtering && self.incus.collapsed.contains(project);
                        let project_for_click = project.clone();

                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .id(SharedString::from(format!("proj-{project}")))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_1()
                                    .px_2()
                                    .py_1()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme::hover()))
                                    .child(
                                        div()
                                            .w(px(10.0))
                                            .text_xs()
                                            .text_color(theme::faint())
                                            .child(if collapsed { "▸" } else { "▾" }),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_xs()
                                            .text_color(theme::dim())
                                            .child(project.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme::faint())
                                            .child(format!("{}", vms.len())),
                                    )
                                    .on_click(cx.listener(move |state, _, _, cx| {
                                        toggle_collapsed(&mut state.incus.collapsed, &project_for_click);
                                        cx.notify();
                                    })),
                            )
                            .when(!collapsed, |el| {
                                el.children(vms.iter().map(|vm| {
                                    let key=self.incus_resource(&vm.id);
                                    let is_active = self.active.as_ref() == Some(&key);
                                    let opened = self.tabs.iter().find(|t| t.id == key);
                                    let pending = self.connecting.iter().any(|p|p.id==key);
                                    let running = vm.running();
                                    let id_open = vm.id.clone();
                                    let id_start = vm.id.clone();
                                    let id_menu = vm.id.clone();

                                    div()
                                        .id(element_id(&vm.id, "vm"))
                                        .group("row")
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap_2()
                                        .pl_5()
                                        .pr_2()
                                        .py_1()
                                        .cursor_pointer()
                                        .when(is_active, |s| s.bg(theme::selected()))
                                        .hover(|s| s.bg(theme::hover()))
                                        .child(status_dot(vm.state))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_sm()
                                                .text_color(if running {
                                                    theme::text()
                                                } else {
                                                    theme::dim()
                                                })
                                                .child(vm.id.name.clone()),
                                        )
                                        .when(!vm.location.is_empty(), |el| {
                                            el.child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_xs()
                                                    .text_color(theme::faint())
                                                    .child(vm.location.clone()),
                                            )
                                        })
                                        .when(pending, |el| {
                                            el.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme::dim())
                                                    .child("…"),
                                            )
                                        })
                                        .when_some(opened.filter(|_| !pending), |el, tab| {
                                            el.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme::accent())
                                                    .child(if tab.restored { "○" } else { "●" }),
                                            )
                                        })
                                        .when(vm.startable() && !self.incus.changing.contains(&vm.id), |el| {
                                            // Starting a VM is an explicit act,
                                            // so it gets its own control rather
                                            // than happening on row click.
                                            el.child(
                                                div()
                                                    .id(element_id(&vm.id, "start"))
                                                    .text_xs()
                                                    .text_color(theme::faint())
                                                    .hover(|s| s.text_color(theme::running()))
                                                    .child("▶")
                                                    .on_click(cx.listener(
                                                        move |state, _, window, cx| {
                                                            state.power_action(
                                                                id_start.clone(),
                                                                PowerAction::Start,
                                                                window,
                                                                cx,
                                                            );
                                                        },
                                                    )),
                                            )
                                        })
                                        .on_click(cx.listener(move |state, _, window, cx| {
                                            state.overlay = Overlay::None;
                                            if running {
                                                state.open_or_focus(id_open.clone(), window, cx);
                                            }
                                        }))
                                        .on_mouse_down(
                                            GpuiMouseButton::Right,
                                            cx.listener(move |state, event: &gpui::MouseDownEvent, _, cx| {
                                                state.release_input();
                                                state.overlay = Overlay::ContextMenu {
                                                    id: id_menu.clone(),
                                                    at: event.position,
                                                    power_menu_open: false,
                                                };
                                                cx.notify();
                                            }),
                                        )
                                }))
                            })
                    })),
            )
            .child(self.render_rdp_sidebar(cx))
    }

    /// The titlebar strip: window chrome, sidebar toggle, and the tabs —
    /// grouped by project the way Chrome groups tabs, since a project is
    /// exactly the "these belong together" boundary here.
    pub(crate) fn render_tab_bar(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let reveal = std::mem::take(&mut self.reveal_tab);
        let mut rows: Vec<gpui::AnyElement> = Vec::new();
        let mut current: Option<SharedString> = None;

        for (index, tab) in self.tabs.iter().enumerate() {
            let serial = tab.serial;
            let project = tab.id.group();
            let color = theme::group(&project);
            let is_active = self.active.as_ref() == Some(&tab.id);
            let collapsed = self.collapsed_groups.contains(&project);

            // Group header: a coloured pill introducing the run of tabs.
            if current.as_ref() != Some(&project) {
                current = Some(project.clone());
                let members = self.tabs.iter().filter(|t| t.id.group() == project).count();
                let project_for_click = project.clone();

                rows.push(
                    div()
                        .id(SharedString::from(format!("group-{project}")))
                        .debug_selector(move || format!("group-{serial}"))
                        .on_mouse_down(GpuiMouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .ml_2()
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .flex_shrink_0()
                        .cursor_pointer()
                        .bg(theme::tint(color, 0.22))
                        .hover(|s| s.bg(theme::tint(color, 0.34)))
                        .child(div().size(px(6.0)).rounded_full().bg(color))
                        .child(div().text_xs().text_color(color).child(project.clone()))
                        .when(collapsed, |el| {
                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(color)
                                    .child(format!("{members}")),
                            )
                        })
                        .on_click(cx.listener(move |state, _, _, cx| {
                            toggle_collapsed(&mut state.collapsed_groups, &project_for_click);
                            cx.notify();
                        }))
                        .into_any_element(),
                );
            }

            // A folded group still shows whichever tab you are looking at.
            if collapsed && !self.visible(tab) {
                continue;
            }

            if reveal && is_active && self.wanted.is_none() {
                self.tab_scroll.scroll_to_item(rows.len());
            }
            let id_focus = tab.id.clone();
            let id_close = tab.id.clone();
            // Hold Cmd and every tab shows the number that selects it.
            let badge =
                (self.held_modifiers.platform && index < 9).then(|| format!("⌘{}", index + 1));

            rows.push(
                div()
                    .id(tab.id.element_id("tab"))
                    .debug_selector(move || format!("tab-{serial}"))
                    .on_mouse_down(GpuiMouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_drag(
                        TabDrag {
                            serial,
                            name: tab.id.name(),
                        },
                        |drag, _, _, cx| cx.new(|_| drag.clone()),
                    )
                    .drag_over::<TabDrag>(|style, _, _, _| style.bg(theme::selected()))
                    .on_drop(cx.listener(move |s, drag: &TabDrag, _, cx| {
                        s.reorder_tab(drag.serial, serial);
                        cx.notify();
                    }))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .h_full()
                    .flex_shrink_0()
                    .cursor_pointer()
                    // The group colour rides along the top edge, so a tab is
                    // readable as "part of that group" at a glance.
                    .border_t_2()
                    .border_color(if is_active {
                        color
                    } else {
                        theme::tint(color, 0.35)
                    })
                    .when(is_active, |s| s.bg(theme::bg()))
                    .when(!is_active, |s| s.hover(|s| s.bg(theme::hover())))
                    .when_some(badge, |el, badge| {
                        el.child(
                            div()
                                .px_1()
                                .rounded_sm()
                                .bg(theme::accent())
                                .text_xs()
                                .text_color(rgb(0xffffff))
                                .child(badge),
                        )
                    })
                    .child(
                        div()
                            .text_sm()
                            .text_color(if is_active {
                                theme::text()
                            } else {
                                theme::dim()
                            })
                            .child(tab.id.name()),
                    )
                    .child(
                        div()
                            .id(tab.id.element_id("close"))
                            .text_xs()
                            .text_color(theme::faint())
                            .hover(|s| s.text_color(theme::danger()))
                            .child("✕")
                            // Swallow the press, not just the click. A click
                            // is armed on mouse-down and fired on mouse-up, so
                            // stopping propagation in the click handler alone
                            // relies on the row's own click losing that race —
                            // which it did on macOS but not on Linux, where
                            // closing a tab immediately reconnected the
                            // console. Eating the mouse-down means the row
                            // never arms, whatever the platform does with the
                            // mouse-up.
                            .on_mouse_down(GpuiMouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(move |state, _, _, cx| {
                                cx.stop_propagation();
                                state.close_tab(&id_close);
                                cx.notify();
                            })),
                    )
                    .on_click(cx.listener(move |state, _, window, cx| {
                        // Selecting a tab never starts a new connection.
                        state.focus_tab(&id_focus, window, cx);
                    }))
                    .into_any_element(),
            );
        }

        // Pending tabs, so clicking a VM shows something immediately.
        for pending in &self.connecting {
            if self.is_open(&pending.id) {
                continue; // A restored tab already shows this attempt.
            }
            let serial = pending.serial;
            if reveal && self.wanted == Some(serial) {
                self.tab_scroll.scroll_to_item(rows.len());
            }
            let id = &pending.id;
            rows.push(
                div()
                    .on_mouse_down(GpuiMouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .h_full()
                    .flex_shrink_0()
                    .child(div().text_sm().text_color(theme::faint()).child(id.name()))
                    .child(div().text_xs().text_color(theme::faint()).child("连接中…"))
                    .child(
                        div()
                            .id(id.element_id("cancel"))
                            .text_xs()
                            .text_color(theme::accent())
                            .cursor_pointer()
                            .child("取消")
                            .on_mouse_down(GpuiMouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |state, _, _, cx| {
                                state.cancel_pending(serial);
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }

        div()
            .flex()
            .flex_row()
            .items_center()
            .flex_shrink_0()
            .w_full()
            .h(px(38.0))
            .bg(theme::panel())
            .border_b_1()
            .border_color(theme::border())
            .overflow_hidden()
            // Interactive children consume the press before it reaches this strip.
            .on_mouse_down(GpuiMouseButton::Left, |event, window, _| {
                if window.is_fullscreen() {
                    return;
                }
                if event.click_count == 2 {
                    window.zoom_window();
                } else {
                    window.start_window_move();
                }
            })
            // Mirrors the sidebar's width so the first tab lines up exactly
            // with the console's left edge.
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .h_full()
                    .flex_shrink_0()
                    .when(self.sidebar_visible, |s| {
                        s.w(px(232.0)).border_r_1().border_color(theme::border())
                    })
                    // Leaves the macOS traffic lights their corner.
                    .child(div().w(px(72.0)).h_full().flex_shrink_0())
                    .child(
                        div()
                            .id("toggle-sidebar")
                            .debug_selector(|| "toggle-sidebar".into())
                            .on_mouse_down(GpuiMouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(34.0))
                            .h_full()
                            .flex_shrink_0()
                            .cursor_pointer()
                            // Drawn rather than typed: a glyph would sit at whatever
                            // weight the system font decides, which never matches a
                            // flat UI. This is a panel outline with its left column
                            // filled — solid when the sidebar is showing.
                            .child(
                                div()
                                    .w(px(15.0))
                                    .h(px(12.0))
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(if self.sidebar_visible {
                                        theme::dim()
                                    } else {
                                        theme::faint()
                                    })
                                    .flex()
                                    .flex_row()
                                    .child(div().w(px(4.0)).h_full().bg(if self.sidebar_visible {
                                        theme::dim()
                                    } else {
                                        theme::faint()
                                    })),
                            )
                            .hover(|s| s.bg(theme::hover()))
                            .on_click(cx.listener(|state, _, _, cx| {
                                state.sidebar_visible = !state.sidebar_visible;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .id("tab-scroll")
                    .track_scroll(&self.tab_scroll)
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .items_center()
                    .overflow_x_scroll()
                    .children(rows),
            )
    }

    pub(crate) fn render_status_bar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tab = self.active_tab();
        let width = window.viewport_size().width;
        let compact = width < px(760.);
        let message = self
            .messages
            .iter()
            .any(|m| m.severity != Severity::ListError);
        let quality = tab.filter(|t| t.rdp.is_some() && t.frame.is_some());
        let detail = tab.map(|t| {
            let Some((w, h)) = t.frame_size() else {
                return t.id.detail().to_string();
            };
            let pointer = if t.handle.absolute_pointer() {
                "绝对定位"
            } else {
                "相对移动"
            };
            let layout = self.host_layout.label();
            if t.rdp.is_some() {
                format!(
                    "{w}×{h}  ·  {}  ·  {pointer}  ·  {layout}  ·  ⌘↩ Windows 键  ·  ⌘C / ⌘V 文本、图片、文件",
                    t.id.detail()
                )
            } else {
                format!("{}  ·  {w}×{h}  ·  {pointer}  ·  {layout}", t.id.detail())
            }
        });

        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .flex_shrink_0()
            .h(px(22.0))
            .px_3()
            .bg(theme::panel())
            .border_t_1()
            .border_color(theme::border())
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .flex_1()
                    .gap_3()
                    .min_w_0()
                    .overflow_hidden()
                    .items_center()
                    .when_some(
                        quality.filter(|_| width >= px(450.) && (!compact || !message)),
                        |el, t| {
                            let mut reading = t.quality;
                            if compact {
                                reading.bandwidth_kbps = None;
                            }
                            if width < px(560.) {
                                reading.rtt_ms = None;
                            }
                            let color = match t.quality.rtt_ms {
                                Some(0..=80) => theme::running(),
                                Some(81..=180) => rgb(0xdca747),
                                Some(_) => theme::danger(),
                                None => theme::dim(),
                            };
                            el.child(
                                div()
                                    .debug_selector(|| "rdp-quality".into())
                                    .flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_1()
                                    .min_w_0()
                                    .max_w(px(245.))
                                    .child(
                                        div().size(px(6.)).rounded_full().flex_shrink_0().bg(color),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .text_color(theme::text())
                                            .child(reading.label()),
                                    ),
                            )
                        },
                    )
                    .when(!message && (!compact || quality.is_none()), |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(theme::faint())
                                .min_w_0()
                                .truncate()
                                .child(detail.unwrap_or_else(|| "未连接".into())),
                        )
                    })
                    .children(
                        self.messages
                            .iter()
                            .filter(|m| m.severity != Severity::ListError)
                            .map(|message| {
                                div()
                                    .text_xs()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(match message.severity {
                                        Severity::Error | Severity::ListError => theme::danger(),
                                        Severity::Notice => theme::accent(),
                                    })
                                    .child(message.text.clone())
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .gap_3()
                    .items_center()
                    .when_some(
                        tab.filter(|t| t.can_resize() && (t.hidpi || window.scale_factor() > 1.)),
                        |el, t| {
                            let serial = t.serial;
                            el.child(
                                div()
                                    .id("rdp-hidpi")
                                    .debug_selector(|| "rdp-hidpi".into())
                                    .text_xs()
                                    .cursor_pointer()
                                    .text_color(if t.hidpi {
                                        theme::accent()
                                    } else {
                                        theme::dim()
                                    })
                                    .hover(|s| s.text_color(theme::text()))
                                    .child(if t.hidpi { "高清 ✓" } else { "高清" })
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        if let Some(tab) = s.active_tab_mut()
                                            && tab.serial == serial
                                            && tab.can_resize()
                                        {
                                            tab.hidpi = !tab.hidpi;
                                            cx.notify();
                                        }
                                    })),
                            )
                        },
                    )
                    .when(
                        tab.is_some_and(|t| t.frame.is_some() && t.challenge.is_none()),
                        |el| {
                            el.child(
                                div()
                                    .id("screenshot")
                                    .debug_selector(|| "screenshot".into())
                                    .flex_shrink_0()
                                    .text_xs()
                                    .cursor_pointer()
                                    .text_color(theme::accent())
                                    .hover(|s| s.text_color(theme::text()))
                                    .child(if self.screenshot_task == Some(Screenshot::Copy) {
                                        "复制中…"
                                    } else if compact {
                                        "截图复制"
                                    } else {
                                        "截图复制 ⌘⇧S"
                                    })
                                    .on_click(cx.listener(|s, _, w, cx| {
                                        s.screenshot(Screenshot::Copy, w, cx)
                                    })),
                            )
                            .child(
                                div()
                                    .id("save-screenshot")
                                    .debug_selector(|| "save-screenshot".into())
                                    .flex_shrink_0()
                                    .text_xs()
                                    .cursor_pointer()
                                    .text_color(theme::dim())
                                    .hover(|s| s.text_color(theme::text()))
                                    .child(if self.screenshot_task == Some(Screenshot::Save) {
                                        "保存中…"
                                    } else {
                                        "另存为…"
                                    })
                                    .on_click(cx.listener(|s, _, w, cx| {
                                        s.screenshot(Screenshot::Save, w, cx)
                                    })),
                            )
                            .child(
                                div()
                                    .id("cad")
                                    .text_xs()
                                    .cursor_pointer()
                                    .text_color(theme::faint())
                                    .hover(|s| s.text_color(theme::text()))
                                    .child(if compact {
                                        "Ctrl+Alt+Del"
                                    } else {
                                        "发送 Ctrl+Alt+Del"
                                    })
                                    .on_click(cx.listener(|state, _, _, _| {
                                        state.send_ctrl_alt_del();
                                    })),
                            )
                        },
                    )
                    .when(self.tabs.len() >= 2, |el| {
                        el.child(
                            div()
                                .id("toggle-split")
                                .debug_selector(|| "toggle-split".into())
                                .flex_shrink_0()
                                .text_xs()
                                .cursor_pointer()
                                .text_color(theme::text())
                                .hover(|s| s.text_color(theme::accent()))
                                .child(if self.split.is_some() {
                                    "合并 ⌘D"
                                } else {
                                    "分屏 ⌘D"
                                })
                                .on_click(cx.listener(|s, _, w, cx| s.toggle_split(w, cx))),
                        )
                    })
                    .when(tab.is_some() || window.is_fullscreen(), |el| {
                        el.child(
                            div()
                                .id("toggle-fullscreen")
                                .debug_selector(|| "toggle-fullscreen".into())
                                .flex_shrink_0()
                                .px_1()
                                .text_xs()
                                .cursor_pointer()
                                .text_color(theme::text())
                                .hover(|s| s.text_color(theme::accent()))
                                .child(if window.is_fullscreen() {
                                    "退出全屏"
                                } else {
                                    "全屏 ⌃⌘F"
                                })
                                .on_click(cx.listener(|s, _, w, cx| s.toggle_fullscreen(w, cx))),
                        )
                    })
                    .when(!compact, |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(theme::faint())
                                .child(concat!("v", env!("CARGO_PKG_VERSION"))),
                        )
                    }),
            )
    }
}
