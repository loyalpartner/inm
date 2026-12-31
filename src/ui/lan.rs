use super::remotes::button;
use crate::{
    Overlay, Workspace, incus_remote,
    lan::{self, Event, Job, Mode, Plan, Share},
    rdp, theme, vnc,
};
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled,
    Window, div, prelude::FluentBuilder, px, relative,
};
use std::path::{Path, PathBuf};

enum Page {
    Start(String),
    Waiting(&'static str),
    Network(Event),
    Review(Plan),
    Saving,
    Done(usize, usize),
}

pub(crate) struct LanPanel {
    page: Page,
    // Dropping the panel stops the listener, advertisement and UI consumer.
    worker: Option<(Job, gpui::Task<()>)>,
}

impl Workspace {
    fn lan_dir(&self) -> Result<PathBuf, String> {
        let dir = self
            .rdp
            .profiles_path()
            .and_then(Path::parent)
            .ok_or("无法读取本机 RDP 配置")?;
        if self.vnc.profiles_path() != Some(dir.join("vnc.json").as_path()) {
            return Err("无法读取本机 VNC 配置".into());
        }
        Ok(dir.to_owned())
    }

    fn share(&self) -> Share {
        Share::local(&self.rdp.items, &self.vnc.items, &self.incus.remotes)
    }

    pub(super) fn open_lan(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.release_input();
        self.overlay = Overlay::Lan(Box::new(LanPanel {
            page: Page::Start(self.share().summary()),
            worker: None,
        }));
        w.focus(&self.remote_focus);
        cx.notify();
    }

    fn start_lan(&mut self, mode: Mode, cx: &mut Context<Self>) {
        // Snapshot local data when the user chooses a peer. Validate and
        // index incoming data off the GPUI thread. Apply rechecks the files.
        let snapshot = matches!(mode, Mode::Receive(_)).then(|| {
            (
                self.lan_dir(),
                self.rdp.items.clone(),
                self.vnc.items.clone(),
                self.incus.remotes.clone(),
            )
        });
        let Overlay::Lan(panel) = &mut self.overlay else {
            return;
        };
        panel.page = match mode {
            Mode::Browse => Page::Network(Event::Found(vec![])),
            Mode::Share(_) => Page::Waiting("正在准备分享…"),
            Mode::Receive(_) => Page::Waiting("正在连接设备…"),
        };
        let (job, mut rx) = Job::start(mode);
        let consumer = cx.spawn(async move |this, cx| {
            let mut snapshot = snapshot;
            while let Some(event) = rx.recv().await {
                let page = if let Event::Received(share) = event {
                    let Some((dir, rdp, vnc, entries)) = snapshot.take() else {
                        break;
                    };
                    let work = cx.background_executor().spawn(async move {
                        let pending = lan::pending(&dir?)?;
                        share.plan(&rdp, &vnc, &entries, pending)
                    });
                    match work.await {
                        Ok(plan) => Page::Review(plan),
                        Err(e) => Page::Network(Event::Failed(e)),
                    }
                } else {
                    Page::Network(event)
                };
                if this
                    .update(cx, |s, cx| {
                        if let Overlay::Lan(panel) = &mut s.overlay {
                            panel.page = page;
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        panel.worker = Some((job, consumer));
        cx.notify();
    }

    fn confirm_pair(&mut self, cx: &mut Context<Self>) {
        let Overlay::Lan(panel) = &mut self.overlay else {
            return;
        };
        let Page::Network(Event::Pair { confirm, .. }) = &mut panel.page else {
            return;
        };
        if let Some(confirm) = confirm.take() {
            let _ = confirm.send(());
            panel.page = Page::Waiting("等待另一台设备确认…");
            cx.notify();
        }
    }

    fn apply_lan(&mut self, cx: &mut Context<Self>) {
        let Ok(dir) = self.lan_dir() else { return };
        let Overlay::Lan(panel) = &mut self.overlay else {
            return;
        };
        let Page::Review(plan) = &mut panel.page else {
            return;
        };
        if plan.count() == 0 {
            return;
        }
        let plan = std::mem::take(plan);
        panel.page = Page::Saving;
        panel.worker = None;
        cx.notify();
        let old_rdp = self.rdp.items.clone();
        let old_vnc = self.vnc.items.clone();
        let work = cx.background_executor().spawn(async move {
            let result = if plan.incus.is_empty() {
                Ok(vec![])
            } else {
                incus_remote::list_remotes()
            }
            .and_then(|entries| plan.apply(&dir, &old_rdp, &old_vnc, &entries));
            let rdp = rdp::RdpProvider::open(Some(dir.join("rdp.json")));
            let vnc = vnc::VncProvider::open(Some(dir.join("vnc.json")));
            (result, rdp, vnc, plan.count(), plan.incus.len())
        });
        cx.spawn(async move |this, cx| {
            let (result, rdp, vnc, total, incus) = work.await;
            let _ = this.update(cx, |s, cx| {
                let Overlay::Lan(panel) = &mut s.overlay else {
                    return;
                };
                if !matches!(panel.page, Page::Saving) {
                    return;
                }
                let result = result.and_then(|_| match rdp.error.as_ref().or(vnc.error.as_ref()) {
                    Some(e) => Err(e.clone()),
                    None => Ok(()),
                });
                panel.page = match result {
                    Ok(()) => Page::Done(total, incus),
                    Err(e) => Page::Network(Event::Failed(e)),
                };
                if rdp.error.is_none() && vnc.error.is_none() {
                    s.rdp = rdp;
                    s.vnc = vnc;
                    s.rebuild_sidebar();
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn close_lan(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if matches!(&self.overlay, Overlay::Lan(p) if !matches!(p.page, Page::Saving)) {
            self.dismiss_overlay(w);
            cx.notify();
        }
    }

    fn preview(plan: &Plan, cx: &mut Context<Self>) -> gpui::Div {
        let rows = plan
            .rdp
            .iter()
            .map(|p| format!("RDP  ·  {}  ·  {} @ {}", p.title(), p.username, p.address))
            .chain(
                plan.vnc
                    .iter()
                    .map(|p| format!("VNC  ·  {}  ·  {}", p.title(), p.address)),
            )
            .chain(
                plan.incus
                    .iter()
                    .map(|p| format!("Incus  ·  {}  ·  {}  ·  待授权", p.name, p.address)),
            );
        let count = plan.count();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(format!(
                "将新增 {count} 条，跳过 {} 条重复或冲突配置",
                plan.skipped
            ))
            .child(
                div()
                    .text_xs()
                    .text_color(theme::dim())
                    .child("保留本机连接和凭据。请核对每个地址，导入后不会自动登录。"),
            )
            .child(
                div()
                    .id("lan-preview")
                    .max_h(px(260.))
                    .overflow_y_scroll()
                    .children(rows.map(|row| div().text_xs().py_1().child(row))),
            )
            .when(count > 0, |el| {
                el.child(
                    button("lan-apply", "一键同步", false)
                        .on_click(cx.listener(|s, _, _, cx| s.apply_lan(cx))),
                )
            })
    }

    fn lan_content(&self, page: &Page, cx: &mut Context<Self>) -> gpui::Div {
        let muted = || div().text_xs().text_color(theme::dim());
        let body = div().flex().flex_col().flex_shrink_0().gap_3();
        match page {
            Page::Start(summary) => {
                let share = button("lan-share", "分享本机配置", false)
                    .on_click(cx.listener(|s, _, _, cx| s.start_lan(Mode::Share(s.share()), cx)));
                let browse = button("lan-browse", "查找设备", false)
                    .on_click(cx.listener(|s, _, _, cx| s.start_lan(Mode::Browse, cx)));
                body.child("在两台电脑上打开此页，一台分享，另一台查找。")
                    .child(muted().child(format!("本机可分享   {summary}")))
                    .child(div().flex().gap_3().child(share).child(browse))
                    .child(muted().child("分享连接地址、名称、分组、RDP 账户、显示及音频选项。密码、证书、私钥和使用记录留在本机。"))
            }
            Page::Network(Event::Sharing(name)) => body
                .child("等待另一台设备选择本机")
                .child(
                    div()
                        .text_xl()
                        .text_color(theme::accent())
                        .child(name.clone()),
                )
                .child(muted().child("有效期 2 分钟。关闭面板即停止分享。")),
            Page::Network(Event::Found(devices)) => {
                let rows = devices.iter().map(|(id, addr)| {
                    let addr = *addr;
                    let connect = button(format!("lan-connect-{addr}"), "连接", false).on_click(
                        cx.listener(move |s, _, _, cx| s.start_lan(Mode::Receive(addr), cx)),
                    );
                    div()
                        .flex()
                        .justify_between()
                        .items_center()
                        .child(format!("{id}    {}", addr.ip()))
                        .child(connect)
                });
                body.child("选择正在分享的设备")
                    .when(devices.is_empty(), |el| {
                        el.child(muted().child(
                            "正在查找… 请确认两台电脑在同一 IPv4 局域网，并允许本地网络访问。",
                        ))
                    })
                    .children(rows)
            }
            Page::Network(Event::Pair {
                code,
                peer,
                sending,
                ..
            }) => {
                let label = if *sending {
                    "配对码一致，允许分享"
                } else {
                    "配对码一致，接收预览"
                };
                body.child(format!("请核对两台设备的配对码   ·   对方 {}", peer.ip()))
                    .child(
                        div()
                            .text_2xl()
                            .text_color(theme::accent())
                            .child(code.clone()),
                    )
                    .child(muted().child("不一致时请立即关闭。双方确认后才传输配置。"))
                    .child(
                        button("lan-confirm", label, false)
                            .on_click(cx.listener(|s, _, _, cx| s.confirm_pair(cx))),
                    )
            }
            Page::Review(plan) => Self::preview(plan, cx),
            Page::Waiting(t) => body.child(*t),
            Page::Saving => body.child("保存配置中…"),
            Page::Network(Event::Sent) => body.child("对方已收到配置预览，分享已停止。"),
            Page::Network(Event::Failed(msg)) => {
                body.child(div().text_color(theme::danger()).child(msg.clone()))
            }
            Page::Done(total, incus) => {
                body.child(format!("已新增 {total} 条连接配置"))
                    .when(*incus > 0, |el| {
                        el.child(
                            button("lan-incus", "前往 Incus 远端管理完成授权", false)
                                .on_click(cx.listener(|s, _, w, cx| s.open_remotes(w, cx))),
                        )
                    })
            }
            Page::Network(Event::Received(_)) => body.child("正在检查重复配置…"),
        }
    }

    pub(crate) fn render_lan(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let Overlay::Lan(panel) = &self.overlay else {
            return None;
        };
        let mut body = div()
            .id("lan-panel")
            .debug_selector(|| "lan-panel".into())
            .track_focus(&self.remote_focus)
            .on_key_down(cx.listener(|s, e: &gpui::KeyDownEvent, w, cx| {
                if e.keystroke.key == "escape" {
                    s.close_lan(w, cx)
                }
            }))
            .flex()
            .flex_col()
            .w(px(548.))
            .max_w(relative(0.95))
            .max_h(relative(0.9))
            .overflow_y_scroll()
            .p_4()
            .gap_3()
            .rounded_lg()
            .shadow_lg()
            .border_1()
            .border_color(theme::border())
            .bg(theme::panel())
            .text_sm()
            .text_color(theme::text())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_shrink_0()
                    .child(
                        div()
                            .text_base()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("局域网同步"),
                    )
                    .when(!matches!(panel.page, Page::Saving), |el| {
                        el.child(
                            button("lan-close", "关闭", false)
                                .on_click(cx.listener(|s, _, w, cx| s.close_lan(w, cx))),
                        )
                    }),
            );
        body = body.child(self.lan_content(&panel.page, cx));
        if !matches!(panel.page, Page::Start(_) | Page::Saving) {
            body = body.child(
                button("lan-back", "返回", false)
                    .on_click(cx.listener(|s, _, w, cx| s.open_lan(w, cx))),
            );
        }
        Some(
            div()
                .absolute()
                .size_full()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::rgba(0x00000077))
                .child(body),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[gpui::test]
    fn settings_is_opt_in_and_review_only_applies_on_click(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let rdp_path = dir.path().join("rdp.json");
        let vnc_path = dir.path().join("vnc.json");
        let (view, cx) = cx.add_window_view(crate::tests::manager);
        cx.update(|_, app| {
            view.update(app, |s, _| {
                s.rdp = rdp::RdpProvider::open(Some(rdp_path.clone()));
                s.vnc = vnc::VncProvider::open(Some(vnc_path.clone()));
            })
        });
        cx.run_until_parked();
        for id in ["sidebar-settings", "settings-lan"] {
            let button = cx.debug_bounds(id).unwrap().center();
            cx.simulate_click(button, Default::default());
        }
        assert!(cx.debug_bounds("lan-share").is_some() && cx.debug_bounds("lan-browse").is_some());
        assert!(cx.update(
            |_, app| matches!(&view.read(app).overlay,Overlay::Lan(p) if p.worker.is_none())
        ));
        cx.simulate_keystrokes("escape");
        assert!(cx.update(|_, app| matches!(view.read(app).overlay, Overlay::None)));
        let plan = Share::local(
            &[rdp::Profile::new(None, "pc,alt", "lee", "北京", "work").unwrap()],
            &[vnc::Profile::new(None, "mac", "Mac", "work").unwrap()],
            &[],
        )
        .plan(&[], &[], &[], vec![])
        .unwrap();
        cx.update(|w, app| {
            view.update(app, |s, cx| {
                s.open_lan(w, cx);
                let Overlay::Lan(p) = &mut s.overlay else {
                    panic!()
                };
                p.page = Page::Review(plan);
            })
        });
        cx.run_until_parked();
        assert!(!rdp_path.exists() && !vnc_path.exists());
        let button = cx.debug_bounds("lan-apply").unwrap().center();
        cx.simulate_click(button, Default::default());
        cx.run_until_parked();
        assert!(cx.update(|_, app| {
            let s = view.read(app);
            s.rdp.items.len() == 1
                && s.vnc.items.len() == 1
                && s.tabs.is_empty()
                && matches!(&s.overlay,Overlay::Lan(p) if matches!(p.page,Page::Done(2,0)))
        }));
        assert!(rdp_path.exists() && vnc_path.exists());
    }
}
