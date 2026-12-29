//! Clipboard gestures, file confirmation and progress for the focused RDP tab.
use super::remotes::button;
use crate::{
    Overlay, Workspace,
    rdp_clipboard::{self, Local, Offer, Output},
    theme,
};
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled,
    Window, div, prelude::FluentBuilder, px, relative,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ClipboardCommand {
    Copy,
    Paste,
    ObserveCopy,
}

impl Workspace {
    fn clipboard_target(&self, window: &Window) -> Option<u64> {
        if !window.is_window_active()
            || !self.console_focus.is_focused(window)
            || !matches!(self.overlay, Overlay::None)
        {
            return None;
        }
        self.active_tab()
            .filter(|t| t.frame.is_some() && t.challenge.is_none() && t.rdp.is_some())
            .map(|t| t.serial)
    }

    pub(super) fn transfer_clipboard(
        &mut self,
        command: ClipboardCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(serial) = self.clipboard_target(window) else {
            return;
        };
        if command != ClipboardCommand::Paste {
            self.begin_clipboard(command, None, window, cx);
            return;
        }
        let local = match Local::read(cx) {
            Ok(local) => local,
            Err(e) => {
                self.report_notice(e, crate::NOTICE_LIFETIME, window, cx);
                cx.notify();
                return;
            }
        };
        self.paste_local(serial, local, window, cx);
    }

    pub(crate) fn paste_local(
        &mut self,
        serial: u64,
        local: Local,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.clipboard_target(window) != Some(serial) {
            return;
        }
        let target = self.active_tab().unwrap().id.detail();
        self.invalidate_paste();
        let request = self.paste_request;
        let generation = self.clipboard_generation;
        let revision = rdp_clipboard::revision();
        cx.spawn_in(window, async move |this, cx| {
            let mut generation = generation;
            if let Local::Files(paths) = &local {
                if paths.len() > rdp_clipboard::MAX_FILES {
                    this.update_in(cx, |s, w, cx| {
                        s.report_notice("一次最多复制 32 个文件", crate::NOTICE_LIFETIME, w, cx);
                        cx.notify();
                    })
                    .ok();
                    return;
                }
                let title = format!("向 {target} 发送 {} 个文件？", paths.len());
                let detail = paths
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join("\n");
                if !matches!(
                    cx.prompt(
                        gpui::PromptLevel::Info,
                        &title,
                        Some(&detail),
                        &["取消", "发送"]
                    )
                    .await,
                    Ok(1)
                ) {
                    return;
                }
                // A native confirmation sheet can briefly deactivate its parent.
                // Re-arm only for the same desktop and the same file selection.
                let Some(current) = this
                    .update_in(cx, |s, w, _| {
                        (s.paste_request == request
                            && s.clipboard_target(w) == Some(serial)
                            && revision == rdp_clipboard::revision())
                        .then_some(s.clipboard_generation)
                    })
                    .ok()
                    .flatten()
                else {
                    return;
                };
                generation = current;
            }
            let result = cx
                .background_executor()
                .spawn(async move { local.prepare() })
                .await;
            this.update_in(cx, |s, w, cx| {
                if s.paste_request != request
                    || s.clipboard_generation != generation
                    || s.clipboard_target(w) != Some(serial)
                    || revision != rdp_clipboard::revision()
                {
                    return;
                }
                match result {
                    Ok(offer) => s.begin_clipboard(ClipboardCommand::Paste, Some(offer), w, cx),
                    Err(e) => {
                        s.report_notice(e, crate::NOTICE_LIFETIME, w, cx);
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    fn begin_clipboard(
        &mut self,
        command: ClipboardCommand,
        offer: Option<Offer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab() else { return };
        let Some(control) = &tab.rdp else { return };
        let serial = tab.serial;
        let clipboard = control.clipboard.clone();
        let observing = command == ClipboardCommand::ObserveCopy;
        let expiry = match &offer {
            Some(Offer::Files(_)) => 120,
            Some(Offer::Image { .. }) => 30,
            _ => 5,
        };
        let mut response = if observing {
            let Some(rx) = clipboard.observe_copy() else {
                return;
            };
            rx
        } else {
            match clipboard.transfer(offer) {
                Ok(rx) => rx,
                Err(msg) => {
                    self.report_notice(msg, crate::NOTICE_LIFETIME, window, cx);
                    cx.notify();
                    return;
                }
            }
        };
        self.invalidate_paste();
        self.clipboard_generation = self.clipboard_generation.wrapping_add(1);
        self.watch_clipboard(clipboard.clone(), cx);
        let generation = self.clipboard_generation;
        let revision = rdp_clipboard::revision();
        cx.spawn_in(window, async move |this, cx| {
            use futures::future::{Either, select};
            use std::time::Duration;
            let mut seconds = if observing { 2 } else { 5 };
            let outcome = loop {
                let timeout = cx.background_executor().timer(Duration::from_secs(seconds));
                match select(&mut response, timeout).await {
                    Either::Left((result, _)) => break result.unwrap_or(Err("剪贴板连接已关闭")),
                    Either::Right(_) if seconds < 120 && clipboard.receiving() => {
                        seconds = 120;
                        this.update_in(cx, |s, w, cx| {
                            if s.clipboard_generation == generation
                                && s.clipboard_target(w) == Some(serial)
                            {
                                s.report_notice(
                                    "正在接收远程剪贴板内容…",
                                    crate::NOTICE_LIFETIME,
                                    w,
                                    cx,
                                );
                                cx.notify();
                            }
                        })
                        .ok();
                    }
                    Either::Right(_) => {
                        break Err("剪贴板操作超时，请检查远程桌面是否允许剪贴板重定向");
                    }
                }
            };
            let outcome = match outcome {
                Ok(None) => {
                    // Windows requests data lazily after the injected Ctrl+V.
                    cx.background_executor()
                        .timer(Duration::from_secs(expiry))
                        .await;
                    this.update_in(cx, |s, w, cx| {
                        if generation == s.clipboard_generation {
                            if matches!(
                                clipboard.file_progress(),
                                Some(rdp_clipboard::Progress::Sending { .. })
                            ) {
                                s.report_notice(
                                    "文件发送已超时，请检查远程目标目录后重试",
                                    crate::NOTICE_LIFETIME,
                                    w,
                                    cx,
                                );
                                s.clipboard_progress = None;
                                cx.notify();
                            }
                            clipboard.cancel();
                        }
                    })
                    .ok();
                    return;
                }
                Ok(Some(data)) => {
                    cx.background_executor()
                        .spawn(async move { Output::prepare(data) })
                        .await
                }
                Err(msg) => Err(msg),
            };
            this.update_in(cx, |s, w, cx| {
                if generation != s.clipboard_generation || s.clipboard_target(w) != Some(serial) {
                    return;
                }
                if s.clipboard_progress.take().is_some() {
                    cx.notify();
                }
                let message = match outcome {
                    Ok(data) if revision == rdp_clipboard::revision() => data
                        .publish(cx, &mut s.clipboard_files)
                        .unwrap_or_else(str::to_owned),
                    Ok(_) => "本机剪贴板已改变，已取消复制".to_owned(),
                    Err(msg) => {
                        clipboard.cancel();
                        if observing && seconds < 120 {
                            return;
                        }
                        msg.to_owned()
                    }
                };
                s.report_notice(message, crate::NOTICE_LIFETIME, w, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Workspace {
    fn watch_clipboard(&mut self, clipboard: rdp_clipboard::Clipboard, cx: &mut Context<Self>) {
        use rdp_clipboard::Progress;
        let generation = self.clipboard_generation;
        if self.clipboard_progress.take().is_some() {
            cx.notify();
        }
        cx.spawn(async move |this, cx| {
            // Coalesce chunk callbacks. Small transfers finish before a panel
            // would be useful, and slow ones stay visible even on an idle desktop.
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(150))
                    .await;
                let keep = this.update(cx, |s, cx| {
                    if s.clipboard_generation != generation {
                        return false;
                    }
                    let next = clipboard.file_progress();
                    if next != Some(Progress::Pending) && next != s.clipboard_progress {
                        s.clipboard_progress = next;
                        cx.notify();
                    }
                    next.is_some()
                });
                if !matches!(keep, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    pub(crate) fn render_clipboard_progress(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        use rdp_clipboard::Progress;
        let (label, done, total) = match self.clipboard_progress? {
            Progress::Pending => return None,
            Progress::Sending { sent, total } => ("发送文件", sent, Some(total)),
            Progress::Receiving { received, total } => ("接收文件", received, total),
        };
        if !matches!(self.overlay, Overlay::None) {
            return None;
        }
        let generation = self.clipboard_generation;
        let ratio = total
            .filter(|n| *n > 0)
            .map(|n| (done as f32 / n as f32).min(1.0));
        let size = |n: u64| {
            if n < 1024 {
                format!("{n} B")
            } else if n < 1024 * 1024 {
                format!("{:.1} KiB", n as f64 / 1024.)
            } else {
                format!("{:.1} MiB", n as f64 / 1048576.)
            }
        };
        let detail = match total {
            Some(n) => format!("{} / {}", size(done), size(n)),
            None if done == 0 => "正在读取文件列表…".to_owned(),
            None => format!("已接收 {}", size(done)),
        };
        Some(
            div()
                .absolute()
                .right(px(14.))
                .bottom(px(if self.fullscreen.active { 14. } else { 36. }))
                .debug_selector(|| "file-transfer".into())
                .occlude()
                .flex()
                .flex_col()
                .w(px(264.))
                .max_w(relative(0.92))
                .gap_1()
                .p_3()
                .border_1()
                .border_color(theme::border())
                .bg(theme::panel())
                .rounded_lg()
                .shadow_lg()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_sm()
                        .text_color(theme::text())
                        .child(label)
                        .child(button("cancel-file-transfer", "取消传输", false).on_click(
                            cx.listener(move |s, _, w, cx| {
                                if s.clipboard_generation != generation
                                    || s.clipboard_progress.is_none()
                                {
                                    return;
                                }
                                s.cancel_clipboard();
                                s.report_notice("已取消文件传输", crate::NOTICE_LIFETIME, w, cx);
                                cx.notify();
                            }),
                        )),
                )
                .child(div().text_xs().text_color(theme::dim()).child(detail))
                .when_some(ratio, |el, ratio| {
                    el.child(
                        div()
                            .h(px(4.))
                            .w_full()
                            .rounded_full()
                            .bg(theme::border())
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(ratio))
                                    .rounded_full()
                                    .bg(theme::accent()),
                            ),
                    )
                }),
        )
    }
}
