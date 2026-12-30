//! Pinned navigation controls above a single list. Provider tabs change
//! visibility only, never the active session or Incus server.
use super::{direct::Protocol, remotes::button, status_dot};
use crate::{
    Overlay, PowerAction, Resource, Severity, Shortcut, Workspace,
    navigation::{Change, Key, Source, View},
    theme, toggle_collapsed,
};
use gpui::{
    AppContext, Context, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use std::sync::Arc;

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

fn header() -> gpui::Div {
    div()
        .flex()
        .items_center()
        .px_3()
        .pt_2()
        .pb_1()
        .gap_2()
        .flex_shrink_0()
        .text_xs()
        .text_color(theme::text())
}

impl Workspace {
    fn remote_status_rows(&self, cx: &mut Context<Self>) -> Vec<impl IntoElement> {
        self.incus
            .remotes
            .iter()
            .filter_map(|entry| {
                let current = entry.name == self.incus.current_remote.as_ref();
                let (label, error) = if current {
                    if !self.incus.vms.is_empty()
                        || self
                            .messages
                            .iter()
                            .any(|m| m.severity == Severity::ListError)
                    {
                        return None;
                    }
                    (
                        if self.incus.refreshing {
                            "加载中…"
                        } else {
                            "暂无实例"
                        },
                        None,
                    )
                } else {
                    match self.inventory.others.get(entry.name.as_str()) {
                        None => ("加载中…", None),
                        Some(Err(e)) => ("不可用 · 重试", Some(e.clone())),
                        Some(Ok((_, vms))) if vms.is_empty() => ("暂无实例", None),
                        _ => return None,
                    }
                };
                let name = entry.name.clone();
                Some(
                    div()
                        .id(SharedString::from(format!("retry-{name}")))
                        .px_3()
                        .py_1()
                        .text_xs()
                        .truncate()
                        .flex_shrink_0()
                        .text_color(if error.is_some() {
                            theme::danger()
                        } else {
                            theme::dim()
                        })
                        .child(format!("{name}  ·  {label}"))
                        .when_some(error, |row, reason| {
                            row.cursor_pointer()
                                .hover(|el| el.bg(theme::hover()))
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.report_notice(
                                        format!("{name} · {reason}"),
                                        crate::NOTICE_LIFETIME,
                                        w,
                                        cx,
                                    );
                                    s.refresh_inventory(w, cx);
                                    cx.notify();
                                }))
                        }),
                )
            })
            .collect()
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
                            cx.notify();
                        }))
                }),
            )
    }

    fn render_search(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let active = self.filter_focus.is_focused(window);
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
            .flex_shrink_0()
            .mx_2()
            .mt_2()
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
            .text_color(if filtering {
                theme::text()
            } else {
                theme::dim()
            })
            .cursor_text()
            .child(div().flex_1().min_w_0().truncate().child(if filtering {
                self.filter.clone()
            } else {
                match self.nav.source {
                    Source::All => "搜索所有连接",
                    Source::Incus => "搜索实例、项目或远端",
                    Source::Rdp => "搜索名称、地址或账户",
                    Source::Vnc => "搜索名称、地址或分组",
                }
                .to_owned()
            }))
            .when(filtering, |e| {
                e.child(
                    button("clear-search", "×", false)
                        .text_sm()
                        .px_1()
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.filter.clear();
                            s.regroup();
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

    fn filters(&self, cx: &mut Context<Self>) -> gpui::Div {
        div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .gap_1()
            .p_2()
            .border_b_1()
            .border_color(theme::border())
            .children(
                [
                    ("nav-favorites", "☆  收藏", View::Favorites),
                    ("nav-recent", "最近", View::Recent),
                ]
                .into_iter()
                .map(|(id, label, view)| {
                    let active = self.nav.view == view;
                    button(id, label, false)
                        .flex()
                        .items_center()
                        .text_color(theme::dim())
                        .when(active, |b| {
                            b.bg(theme::selected())
                                .text_color(theme::text())
                                .child("  ×")
                        })
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.nav.view = if s.nav.view == view {
                                View::Browse
                            } else {
                                view
                            };
                            s.regroup();
                            cx.notify();
                        }))
                }),
            )
            .child(div().flex_1())
            .when(
                self.nav.view == View::Recent
                    && self.filter.is_empty()
                    && self
                        .nav
                        .activity
                        .recent
                        .iter()
                        .any(|k| self.nav.source.includes(k)),
                |e| {
                    e.child(
                        button("nav-clear-recent", "清空", false)
                            .on_click(cx.listener(|s, _, w, cx| s.clear_recent(w, cx))),
                    )
                },
            )
    }

    fn clear_recent(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let source = self.nav.source;
        let question = match source {
            Source::All => "清空所有最近连接？",
            Source::Incus => "清空 Incus 的最近连接？",
            Source::Rdp => "清空 RDP 的最近连接？",
            Source::Vnc => "清空 VNC 的最近连接？",
        };
        self.release_input();
        cx.spawn_in(w, async move |this, cx| {
            let answer = cx.prompt(
                gpui::PromptLevel::Warning,
                question,
                Some("收藏、已保存的配置和当前会话都会保留。"),
                &["取消", "清空"],
            );
            if matches!(answer.await, Ok(1)) {
                this.update(cx, |s, cx| {
                    s.record_activity(Change::ClearRecent(source), cx)
                })
                .ok();
            }
        })
        .detach();
    }

    pub(crate) fn render_sidebar(&self, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        let source = self.nav.source;
        let list = div()
            .id(SharedString::from(format!(
                "connections-{}-{}",
                source as u8, self.nav.view as u8
            )))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .pb_2()
            .overflow_y_scroll()
            .when(matches!(source, Source::All | Source::Incus), |list| {
                list.child(self.incus_list(cx))
            })
            .when(matches!(source, Source::All | Source::Rdp), |list| {
                list.child(self.direct_list(Protocol::Rdp, cx))
            })
            .when(matches!(source, Source::All | Source::Vnc), |list| {
                list.child(self.direct_list(Protocol::Vnc, cx))
            });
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
            .child(self.render_search(window, cx))
            .child(self.filters(cx))
            .child(list)
    }

    fn empty_text(&self, kind: Source) -> &'static str {
        if !self.filter.is_empty() {
            return "没有匹配的连接";
        }
        match self.nav.view {
            View::Favorites => "点击连接旁的 ☆ 添加收藏",
            View::Recent => "连接成功后会显示在这里",
            View::Browse if kind != Source::Incus => "还没有保存的远程桌面",
            View::Browse if self.incus.refreshing => "正在加载实例…",
            View::Browse => "暂无实例",
        }
    }

    fn incus_list(&self, cx: &mut Context<Self>) -> gpui::Div {
        let mut rows = div().flex().flex_col().flex_shrink_0();
        let groups = &self.incus.grouped;
        let count: usize = groups.iter().map(|g| g.vms.len()).sum();
        let remote = if self.inventory.all {
            "全部远端"
        } else {
            self.incus.current_remote.as_ref()
        };
        rows = rows.child(
            header()
                .child(div().child(format!("Incus  {count}")))
                .child(div().flex_1())
                .child(
                    div()
                        .id("remote-switcher-toggle")
                        .debug_selector(|| "remote-switcher-toggle".into())
                        .min_w_0()
                        .truncate()
                        .cursor_pointer()
                        .py_1()
                        .text_color(theme::dim())
                        .hover(|e| e.text_color(theme::text()))
                        .child(format!("{remote} ▾"))
                        .on_click(cx.listener(|s, ev: &gpui::ClickEvent, _, cx| {
                            s.release_input();
                            s.overlay = Overlay::RemoteSwitcher(ev.position().y);
                            cx.notify();
                        })),
                )
                .child(
                    button("refresh", "⟳", false)
                        .px_1()
                        .text_sm()
                        .on_click(cx.listener(|s, _, w, cx| s.refresh_inventory(w, cx))),
                ),
        );
        let mut has_status = false;
        for msg in self
            .messages
            .iter()
            .filter(|m| m.severity == Severity::ListError)
        {
            rows = rows.child(hint(msg.text.clone()).text_color(theme::danger()));
            has_status = true;
        }
        if self.inventory.all {
            let statuses = self.remote_status_rows(cx);
            has_status |= !statuses.is_empty();
            rows = rows.children(statuses);
        }
        if count == 0 && !has_status {
            return rows.child(hint(self.empty_text(Source::Incus)));
        }
        if self.nav.view == View::Recent {
            let mut recent: Vec<_> = groups
                .iter()
                .flat_map(|g| g.vms.iter().map(|(vm, key)| (&g.remote, vm, key)))
                .collect();
            recent.sort_by_key(|(_, _, k)| {
                k.as_ref().and_then(|k| self.nav.activity.recent_index(k))
            });
            return rows.children(
                recent
                    .into_iter()
                    .map(|(remote, vm, key)| self.vm_row(remote, vm, key.as_ref(), cx)),
            );
        }
        for group in groups {
            let remote = &group.remote;
            let project = &group.project;
            let key: SharedString = format!("{}:{remote}{project}", remote.len()).into();
            let collapsed = self.filter.is_empty()
                && self.nav.view == View::Browse
                && self.incus.collapsed.contains(&key);
            let name = if self.inventory.all {
                format!("{remote} / {project}")
            } else {
                project.to_string()
            };
            rows = rows.child(
                self.group_header(format!("proj-{key}"), name, collapsed)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if !s.filter.is_empty() || s.nav.view != View::Browse {
                            return;
                        }
                        toggle_collapsed(&mut s.incus.collapsed, &key);
                        cx.notify();
                    })),
            );
            if !collapsed {
                rows = rows.children(
                    group
                        .vms
                        .iter()
                        .map(|(vm, key)| self.vm_row(remote, vm, key.as_ref(), cx)),
                );
            }
        }
        rows
    }

    fn group_header(&self, id: String, name: String, collapsed: bool) -> gpui::Stateful<gpui::Div> {
        let expandable = self.filter.is_empty() && self.nav.view == View::Browse;
        div()
            .id(SharedString::from(id))
            .px_3()
            .py_1()
            .text_xs()
            .flex_shrink_0()
            .text_color(theme::dim())
            .truncate()
            .when(expandable, |e| {
                e.cursor_pointer().hover(|s| s.bg(theme::hover()))
            })
            .child(if !expandable {
                name
            } else if collapsed {
                format!("▸   {name}")
            } else {
                format!("▾   {name}")
            })
    }

    pub(crate) fn visible_profiles(&self, source: Source, needle: &str) -> Vec<Resource> {
        let mut rows: Vec<_> = match source {
            Source::Rdp => self
                .rdp
                .items
                .iter()
                .filter(|p| p.matches(needle) && self.nav.visible(Some(&Key::Rdp(p.id))))
                .map(|p| Resource::Rdp(Arc::new(p.clone())))
                .collect(),
            Source::Vnc => self
                .vnc
                .items
                .iter()
                .filter(|p| p.matches(needle) && self.nav.visible(Some(&Key::Vnc { vnc: p.id })))
                .map(|p| Resource::Vnc(Arc::new(p.clone())))
                .collect(),
            _ => return vec![],
        };
        if self.nav.view == View::Recent {
            rows.sort_by_key(|row| {
                self.nav_key(row)
                    .and_then(|k| self.nav.activity.recent_index(&k))
            });
        }
        rows
    }

    fn direct_list(&self, protocol: Protocol, cx: &mut Context<Self>) -> gpui::Div {
        let (source, title, add, error) = match protocol {
            Protocol::Rdp => (Source::Rdp, "RDP", "rdp-add", &self.rdp.error),
            Protocol::Vnc => (Source::Vnc, "VNC", "vnc-add", &self.vnc.error),
        };
        let profiles = self.visible_profiles(source, &self.filter.to_lowercase());
        let mut rows = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .when(self.nav.source == Source::All, |list| {
                list.mt_1().border_t_1().border_color(theme::border())
            })
            .child(
                header()
                    .child(div().child(format!("{title}  {}", profiles.len())))
                    .child(div().flex_1())
                    .child(button(add, "＋ 连接", false).px_1().on_click(cx.listener(
                        move |s, _, w, cx| match protocol {
                            Protocol::Rdp => s.open_rdp(None, None, w, cx),
                            Protocol::Vnc => s.open_vnc(None, w, cx),
                        },
                    ))),
            );
        if let Some(error) = error {
            rows = rows.child(hint(error.clone()).text_color(theme::danger()));
        } else if profiles.is_empty() {
            return rows.child(hint(self.empty_text(source)));
        }
        let mut last = None;
        for id in profiles {
            let (group, detail) = match &id {
                Resource::Rdp(p) => (&p.group, format!("{} @ {}", p.username, p.address)),
                Resource::Vnc(p) => (&p.group, p.address.clone()),
                Resource::Incus { .. } => continue,
            };
            if self.nav.view != View::Recent && !group.is_empty() {
                let group_id = (source, group.clone());
                let collapsed = self.filter.is_empty()
                    && self.nav.view == View::Browse
                    && self.nav.collapsed.contains(&group_id);
                if last.as_ref() != Some(group) {
                    rows = rows.child(
                        self.group_header(
                            format!("{title}-group-{group}"),
                            group.clone(),
                            collapsed,
                        )
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if !s.filter.is_empty() || s.nav.view != View::Browse {
                                return;
                            }
                            if !s.nav.collapsed.remove(&group_id) {
                                s.nav.collapsed.insert(group_id.clone());
                            }
                            cx.notify();
                        })),
                    );
                    last = Some(group.clone());
                }
                if collapsed {
                    continue;
                }
            }
            let key = self.nav_key(&id);
            let row = self.connection_row(id.clone(), None, Some(detail), cx);
            rows = rows.child(self.row_actions(row, id, key.as_ref(), cx));
        }
        rows
    }

    fn vm_row(
        &self,
        remote: &SharedString,
        vm: &crate::Vm,
        bookmark: Option<&Key>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let id = Resource::Incus {
            remote: remote.clone(),
            vm: vm.id.clone(),
        };
        let subtitle = if self.nav.view == View::Recent {
            Some(format!("{remote} / {}", vm.id.project))
        } else if !vm.location.is_empty() {
            Some(vm.location.to_string())
        } else {
            None
        };
        let start = vm.startable()
            && !self
                .incus
                .changing
                .contains(&(remote.clone(), vm.id.clone()));
        let start_id = id.element_id("start");
        let (remote, vm_id) = (remote.clone(), vm.id.clone());
        let row = self.connection_row(id.clone(), Some(vm.state), subtitle, cx);
        let row = row.when(start, |row| {
            row.child(
                button(start_id, "▶", false)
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
        });
        self.row_actions(row, id, bookmark, cx)
    }

    fn connection_row(
        &self,
        id: Resource,
        state: Option<crate::incus::Status>,
        subtitle: Option<String>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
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
        let available = state.is_none_or(|s| s == crate::incus::Status::Running);
        let tip: SharedString = format!("{}\n{}", id.name(), id.detail()).into();
        let context = id.clone();
        let row_id = id.element_id("vm");
        div()
            .debug_selector(|| row_id.to_string())
            .id(row_id)
            .flex()
            .items_center()
            .gap_1()
            .mx_1()
            .pl_3()
            .pr_1()
            .py_1()
            .rounded_md()
            .flex_shrink_0()
            .min_h(px(32.))
            .cursor_pointer()
            .when(active, |e| e.bg(theme::selected()))
            .when(!active, |e| e.hover(|s| s.bg(theme::hover())))
            .child(
                div()
                    .w(px(12.))
                    .flex_shrink_0()
                    .when_some(state, |e, s| e.child(status_dot(s)))
                    .when(state.is_none(), |e| {
                        e.child(
                            div()
                                .size(px(6.))
                                .rounded_full()
                                .border_1()
                                .border_color(theme::dim()),
                        )
                    }),
            )
            .child(
                div()
                    .id(id.element_id("label"))
                    .min_w_0()
                    .flex_1()
                    .text_sm()
                    .tooltip(move |_, cx| cx.new(|_| RowTip(tip.clone())).into())
                    .text_color(if available {
                        theme::text()
                    } else {
                        theme::dim()
                    })
                    .child(div().truncate().child(id.name()))
                    .when_some(subtitle, |e, text| {
                        e.child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(theme::dim())
                                .child(text),
                        )
                    }),
            )
            .when_some(status, |e, mark| {
                e.child(div().text_xs().text_color(theme::accent()).child(mark))
            })
            .on_click(cx.listener(move |s, ev: &gpui::ClickEvent, w, cx| {
                if available {
                    s.open_resource(&id, w, cx);
                } else {
                    s.row_menu(&id, ev.position(), w, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |s, e: &gpui::MouseDownEvent, w, cx| {
                    s.row_menu(&context, e.position, w, cx)
                }),
            )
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
