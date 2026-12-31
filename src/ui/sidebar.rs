//! Pinned navigation controls above a single list. Provider tabs change
//! visibility only, never the active session or Incus server.
use super::{remotes::button, status_dot};
use crate::{
    Overlay, PowerAction, Resource, Severity, Shortcut, Workspace,
    navigation::{Change, Key, Row, Source},
    theme,
};
use gpui::{
    AppContext, Context, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

pub(super) const WIDTH: f32 = 248.;

struct RowTip(SharedString);

impl gpui::Render for RowTip {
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

fn hint(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .px_3()
        .py_2()
        .text_xs()
        .text_color(theme::dim())
        .child(text.into())
}

#[derive(Clone, Copy)]
pub(crate) enum SidebarMenu {
    Add,
    Settings,
}

impl Workspace {
    fn menu_button(
        &self,
        id: &'static str,
        label: &'static str,
        menu: SidebarMenu,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        button(id, label, false)
            .text_color(theme::text())
            .on_click(cx.listener(move |s, e: &gpui::ClickEvent, _, cx| {
                s.release_input();
                s.overlay = Overlay::SidebarMenu(menu, e.position().y);
                cx.notify();
            }))
    }

    pub(crate) fn render_sidebar_menu(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let Overlay::SidebarMenu(menu, anchor) = self.overlay else {
            return None;
        };
        let height = window.viewport_size().height;
        let show_clear = self.nav.activity.has_history(self.nav.source);
        let top = match menu {
            SidebarMenu::Add => anchor + px(16.),
            SidebarMenu::Settings => anchor - px(if show_clear { 186. } else { 154. }),
        }
        .clamp(px(4.), (height - px(155.)).max(px(4.)));
        let item = |id, title| {
            button(id, title, false)
                .px_3()
                .py_1p5()
                .text_sm()
                .text_color(theme::text())
        };
        let panel = div()
            .id("sidebar-menu")
            .on_mouse_down_out(cx.listener(|s, _, w, cx| {
                s.dismiss_overlay(w);
                cx.notify();
            }))
            .absolute()
            .top(top)
            .left(px(12.))
            .w(px(WIDTH - 24.))
            .max_h((height - top - px(4.)).max(px(0.)))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .p_1()
            .rounded_lg()
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border())
            .shadow_lg();
        let panel = match menu {
            SidebarMenu::Add => panel
                .child(
                    item("rdp-add", "新建 RDP 连接…")
                        .on_click(cx.listener(|s, _, w, cx| s.open_rdp(None, None, w, cx))),
                )
                .child(
                    item("vnc-add", "新建 VNC 连接…")
                        .on_click(cx.listener(|s, _, w, cx| s.open_vnc(None, w, cx))),
                )
                .child(
                    item("incus-add", "添加 Incus 远端…")
                        .on_click(cx.listener(|s, _, w, cx| s.add_remote(w, cx))),
                ),
            SidebarMenu::Settings => panel
                .child(
                    item("manage-remotes", "管理 Incus 远端…")
                        .on_click(cx.listener(|s, _, w, cx| s.open_remotes(w, cx))),
                )
                .child(
                    item("settings-lan", "局域网同步…")
                        .on_click(cx.listener(|s, _, w, cx| s.open_lan(w, cx))),
                )
                .child(
                    item("settings-shortcuts", "快捷键…")
                        .on_click(cx.listener(|s, _, w, cx| s.open_tools(true, w, cx))),
                )
                .child(
                    item("settings-diagnostics", "连接诊断…")
                        .on_click(cx.listener(|s, _, w, cx| s.open_tools(false, w, cx))),
                )
                .when(show_clear, |el| {
                    el.child(
                        item("nav-clear-recent", "清空使用记录…").on_click(cx.listener(
                            |s, _, w, cx| {
                                s.dismiss_overlay(w);
                                s.clear_history(w, cx);
                            },
                        )),
                    )
                }),
        };
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .child(panel),
        )
    }

    fn source_tabs(&self, cx: &mut Context<Self>) -> gpui::Div {
        div()
            .flex()
            .flex_shrink_0()
            .mx_2()
            .mt_2()
            .p(px(3.))
            .gap_1()
            .bg(theme::bg())
            .rounded_lg()
            .children(
                [
                    ("source-all", "全部", Source::All),
                    ("source-incus", "Incus", Source::Incus),
                    ("source-rdp", "RDP", Source::Rdp),
                    ("source-vnc", "VNC", Source::Vnc),
                ]
                .into_iter()
                .map(|(id, label, source)| {
                    let selected = self.nav.source == source;
                    div()
                        .id(id)
                        .debug_selector(move || id.to_string())
                        .flex()
                        .flex_1()
                        .justify_center()
                        .items_center()
                        .h(px(27.))
                        .text_sm()
                        .rounded_md()
                        .cursor_pointer()
                        .when(selected, |e| {
                            e.bg(theme::border()).text_color(gpui::rgb(0xffffff))
                        })
                        .when(!selected, |e| {
                            e.text_color(theme::dim())
                                .hover(|h| h.bg(theme::hover()).text_color(theme::text()))
                        })
                        .child(label)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.nav.source = source;
                            s.rank_sidebar();
                            cx.notify();
                        }))
                }),
            )
    }

    fn render_search(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let active = self.filter_focus.is_focused(window) && matches!(self.overlay, Overlay::None);
        let placeholder = match self.nav.source {
            Source::All => "搜索所有连接",
            Source::Incus => "搜索实例、项目或远端",
            Source::Rdp => "搜索名称、地址或账户",
            Source::Vnc => "搜索名称、地址或分组",
        };
        let filtering = !self.filter.is_empty();
        div()
            .id("filter")
            .debug_selector(|| "filter".into())
            .track_focus(&self.filter_focus)
            .key_context("Filter")
            .on_key_down(
                cx.listener(|state, event: &gpui::KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" && state.dismiss_overlay(window) {
                        cx.notify();
                        return;
                    }
                    if !matches!(state.overlay, Overlay::None)
                        || state.handle_shortcut(&event.keystroke, window, cx)
                    {
                        return;
                    }
                    if event.keystroke.key == "escape" && state.filter.is_empty() {
                        window.focus(&state.console_focus);
                        return;
                    }
                    state.handle_filter_key(&event.keystroke, cx);
                }),
            )
            .flex()
            .items_center()
            .flex_1()
            .min_w_0()
            .px_2()
            .h(px(30.))
            .rounded_md()
            .bg(theme::bg())
            .border_1()
            .border_color(if active {
                theme::accent()
            } else {
                theme::border()
            })
            .text_xs()
            .text_color(theme::text())
            .cursor_text()
            .child(div().flex_1().min_w_0().child(super::input_text(
                self.filter.clone(),
                placeholder,
                active.then_some(&self.filter_focus),
            )))
            .when(filtering, |e| {
                e.child(
                    button("clear-search", "×", false)
                        .text_sm()
                        .px_1()
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.filter.clear();
                            s.rebuild_sidebar();
                            w.focus(&s.filter_focus);
                            cx.notify();
                        })),
                )
            })
            .when(!filtering, |e| {
                e.child(
                    div()
                        .text_color(theme::faint())
                        .child(self.bindings.label(Shortcut::Search)),
                )
            })
    }

    fn clear_history(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let source = self.nav.source;
        let question = match source {
            Source::All => "清空所有使用记录？",
            Source::Incus => "清空 Incus 的使用记录？",
            Source::Rdp => "清空 RDP 的使用记录？",
            Source::Vnc => "清空 VNC 的使用记录？",
        };
        self.release_input();
        cx.spawn_in(w, async move |this, cx| {
            let answer = cx.prompt(
                gpui::PromptLevel::Warning,
                question,
                Some("将重置使用频率和最近连接顺序。收藏、配置和当前会话都会保留。"),
                &["取消", "清空"],
            );
            if matches!(answer.await, Ok(1)) {
                this.update(cx, |s, cx| {
                    s.record_activity(Change::ClearHistory(source), cx)
                })
                .ok();
            }
        })
        .detach();
    }

    fn retry_remote(
        &self,
        name: &str,
        detail: SharedString,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let reason = detail.clone();
        div()
            .id(SharedString::from(format!("retry-{name}")))
            .flex_shrink_0()
            .cursor_pointer()
            .hover(|e| e.bg(theme::hover()))
            .tooltip(move |_, cx| cx.new(|_| RowTip(reason.clone())).into())
            .child(
                hint(format!("{name} 不可用 · 重试"))
                    .truncate()
                    .text_color(theme::danger()),
            )
            .on_click(cx.listener(move |s, _, w, cx| {
                s.report_notice(detail.clone(), crate::NOTICE_LIFETIME, w, cx);
                s.refresh_connections(w, cx);
            }))
    }

    pub(crate) fn render_sidebar(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let source = self.nav.source;
        let mut list = div()
            .id(SharedString::from(format!("connections-{}", source as u8)))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .pb_2()
            .overflow_y_scroll()
            .children(self.nav.rows.iter().map(|row| self.connection_row(row, cx)));
        let incus = matches!(source, Source::All | Source::Incus);
        if self.nav.rows.is_empty() {
            list = list.child(hint(if !self.filter.is_empty() {
                "没有匹配的连接"
            } else if incus
                && (self.incus.refreshing
                    || self.incus.remotes.iter().any(|r| {
                        r.name != self.incus.current_remote.as_ref()
                            && !self.inventory.others.contains_key(r.name.as_str())
                    }))
            {
                "正在加载实例…"
            } else {
                "暂无连接，点击 ＋ 添加"
            }));
        }
        for (kind, error) in [
            (Source::Rdp, &self.rdp.error),
            (Source::Vnc, &self.vnc.error),
        ] {
            if (source == Source::All || source == kind)
                && let Some(error) = error
            {
                list = list.child(hint(error.clone()).text_color(theme::danger()));
            }
        }
        if incus && self.filter.is_empty() {
            if let Some(msg) = self
                .messages
                .iter()
                .find(|m| m.severity == Severity::ListError)
            {
                list =
                    list.child(self.retry_remote(&self.incus.current_remote, msg.text.clone(), cx));
            }
            for (name, result) in &self.inventory.others {
                if let Err(reason) = result {
                    list = list.child(self.retry_remote(
                        name,
                        format!("{name} · {reason}").into(),
                        cx,
                    ));
                }
            }
        }
        div()
            .flex()
            .flex_col()
            .w(px(WIDTH))
            .flex_shrink_0()
            .h_full()
            .bg(theme::panel())
            .border_r_1()
            .border_color(theme::border())
            .overflow_hidden()
            .child(self.source_tabs(cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .gap_1()
                    .m_2()
                    .child(self.render_search(window, cx))
                    .child(
                        self.menu_button("connection-add", "＋", SidebarMenu::Add, cx)
                            .text_lg()
                            .px_1(),
                    ),
            )
            .child(list)
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .justify_between()
                    .px_2()
                    .py_1()
                    .border_t_1()
                    .border_color(theme::border())
                    .child(self.menu_button(
                        "sidebar-settings",
                        "⚙ 设置",
                        SidebarMenu::Settings,
                        cx,
                    ))
                    .child(
                        button("refresh", "⟳ 刷新", false)
                            .text_color(theme::text())
                            .on_click(cx.listener(|s, _, w, cx| s.refresh_connections(w, cx))),
                    ),
            )
    }

    fn connection_row(&self, entry: &Row, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let id = entry.choice.id.clone();
        let state = entry.choice.state;
        let available = entry.choice.available();
        let tab = match &id {
            Resource::Incus { .. } => self.tabs.iter().find(|t| t.id == id),
            Resource::Rdp(p) => self.profile_tab(p.id),
            Resource::Vnc(p) => self.vnc_tab(p.id),
        };
        let active = tab.is_some_and(|t| self.active.as_ref() == Some(&t.id));
        let pending = self.connecting.iter().any(|p| p.id == id);
        let status = if pending {
            Some("…")
        } else {
            tab.map(|t| {
                if t.restored || t.disconnected.is_some() {
                    "○"
                } else if t.reconnecting.is_some() {
                    "↻"
                } else if t.frame.is_none() {
                    "…"
                } else {
                    "●"
                }
            })
        };

        let mut tip = format!("{}\n{}", id.name(), id.detail());
        if let Some(location) = &entry.choice.location {
            tip.push_str(&format!(" · {location}"));
        }
        let tip = SharedString::from(tip);
        let open = id.clone();
        let context = id.clone();
        let row_id = id.element_id("vm");
        let row = div()
            .debug_selector(|| row_id.to_string())
            .id(row_id)
            .group("connection-row")
            .flex()
            .items_center()
            .gap_1()
            .mx_1()
            .pl_3()
            .pr_1()
            .rounded_md()
            .flex_shrink_0()
            .h(px(34.))
            .cursor_pointer()
            .when(active, |e| e.bg(theme::selected()))
            .when(!active, |e| e.hover(|s| s.bg(theme::hover())))
            .tooltip(move |_, cx| cx.new(|_| RowTip(tip.clone())).into())
            .child(
                div()
                    .w(px(12.))
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(theme::accent())
                    .when_some(status, |e, mark| e.child(mark))
                    .when(status.is_none(), |e| {
                        e.when_some(state, |e, s| e.child(status_dot(s))).when(
                            state.is_none(),
                            |e| {
                                e.child(
                                    div()
                                        .size(px(6.))
                                        .rounded_full()
                                        .border_1()
                                        .border_color(theme::dim()),
                                )
                            },
                        )
                    }),
            )
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .truncate()
                    .text_sm()
                    .text_color(if available {
                        theme::text()
                    } else {
                        theme::dim()
                    })
                    .child(id.name()),
            )
            .when_some(entry.hint.clone(), |e, text| {
                e.child(
                    div()
                        .max_w(px(90.))
                        .truncate()
                        .text_xs()
                        .text_color(theme::dim())
                        .child(text),
                )
            })
            .on_click(cx.listener(move |s, ev: &gpui::ClickEvent, w, cx| {
                if available {
                    s.open_resource(&open, w, cx);
                } else {
                    s.row_menu(&open, ev.position(), w, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |s, e: &gpui::MouseDownEvent, w, cx| {
                    s.row_menu(&context, e.position, w, cx)
                }),
            );
        let row = if let Resource::Incus { remote, vm } = &id
            && state.is_some_and(crate::incus::Status::startable)
            && !self.incus.changing.contains(&(remote.clone(), vm.clone()))
        {
            let (remote, vm_id) = (remote.clone(), vm.clone());
            row.child(
                button(id.element_id("start"), "▶", false)
                    .opacity(0.)
                    .group_hover("connection-row", |s| s.opacity(1.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .px_1()
                    .text_color(theme::dim())
                    .on_click(cx.listener(move |s, _, w, cx| {
                        cx.stop_propagation();
                        if s.select_vm_source(&remote, &vm_id, w, cx)
                            && s.incus.vms.iter().any(|v| v.id == vm_id && v.startable())
                        {
                            s.power_action(vm_id.clone(), PowerAction::Start, w, cx);
                        }
                    })),
            )
        } else {
            row
        };
        self.row_actions(row, id, entry.key.as_ref(), cx)
    }

    fn row_actions(
        &self,
        row: gpui::Stateful<gpui::Div>,
        id: Resource,
        key: Option<&Key>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let star_id = match &id {
            Resource::Rdp(p) => SharedString::from(format!("favorite-{}", p.id)),
            _ => id.element_id("favorite"),
        };
        row.when_some(key, |row, key| {
            let favorite = self.nav.activity.favorites.contains(key);
            let key = key.clone();
            row.child(
                button(star_id, if favorite { "★" } else { "☆" }, false)
                    .px_1()
                    .text_sm()
                    .when(!favorite, |e| {
                        e.opacity(0.)
                            .group_hover("connection-row", |s| s.opacity(1.))
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .text_color(if favorite {
                        gpui::rgb(0xe4b452)
                    } else {
                        theme::faint()
                    })
                    .on_click(cx.listener(move |s, _, _, cx| {
                        cx.stop_propagation();
                        s.record_activity(Change::Favorite(key.clone(), !favorite), cx)
                    })),
            )
        })
        .child(
            button(id.element_id("more"), "•••", false)
                .px_1()
                .text_xs()
                .opacity(0.)
                .group_hover("connection-row", |s| s.opacity(1.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .text_color(theme::dim())
                .on_click(cx.listener(move |s, event: &gpui::ClickEvent, w, cx| {
                    cx.stop_propagation();
                    s.row_menu(&id, event.position(), w, cx);
                })),
        )
    }

    fn row_menu(
        &mut self,
        id: &Resource,
        at: gpui::Point<gpui::Pixels>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let menu = match id {
            Resource::Incus { remote, vm } => {
                if !self.select_vm_source(remote, vm, w, cx) {
                    return;
                }
                Overlay::ContextMenu {
                    id: vm.clone(),
                    at,
                    power_menu_open: false,
                }
            }
            Resource::Rdp(_) | Resource::Vnc(_) => Overlay::ProfileMenu {
                target: id.clone(),
                at,
            },
        };
        self.release_input();
        self.overlay = menu;
        cx.notify();
    }
}
