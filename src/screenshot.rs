//! Export the guest pixels captured at click time, independent of the
//! window size, screen scale, foreground tab and subsequent frame delivery.
use crate::{NOTICE_LIFETIME, Overlay, Workspace};
use gpui::{Context, RenderImage, Window};
use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
use std::io::{BufWriter, Write};
use std::path::PathBuf;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Screenshot {
    Copy,
    Save,
}

fn encode_png(frame: &RenderImage, writer: impl Write) -> Result<(), String> {
    let mut rgba = frame.as_bytes(0).ok_or("当前没有画面")?.to_vec();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let size = frame.size(0);
    PngEncoder::new(writer)
        .write_image(
            &rgba,
            size.width.into(),
            size.height.into(),
            ExtendedColorType::Rgba8,
        )
        .map_err(|e| e.to_string())
}

// GPUI 0.2.2's Linux backends advertise text only. Offer image/png
// explicitly using the session's native clipboard utility.
#[cfg(all(target_os = "linux", not(test)))]
pub(crate) fn clipboard_image(png: Vec<u8>) -> Result<Option<gpui::ClipboardItem>, String> {
    use std::process::{Command, Stdio};
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let (tool, args): (&str, &[&str]) = if wayland {
        ("wl-copy", &["--type", "image/png"])
    } else {
        (
            "xclip",
            &["-selection", "clipboard", "-t", "image/png", "-i"],
        )
    };
    let mut child = Command::new(tool)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| format!("无法启动 {tool}，请安装后重试或选择另存为"))?;
    let result = child.stdin.take().unwrap().write_all(&png);
    let status = child.wait().map_err(|e| e.to_string())?;
    if result.is_err() || !status.success() {
        return Err(format!("{tool} 写入图片失败"));
    }
    Ok(None)
}

#[cfg(any(not(target_os = "linux"), test))]
pub(crate) fn clipboard_image(png: Vec<u8>) -> Result<Option<gpui::ClipboardItem>, String> {
    let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, png);
    Ok(Some(gpui::ClipboardItem::new_image(&image)))
}

fn save_png(frame: &RenderImage, mut path: PathBuf) -> Result<PathBuf, String> {
    let explicit = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("png"));
    if !explicit {
        path.as_mut_os_string().push(".png");
    }
    let parent = path.parent().ok_or("请选择文件路径")?;
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    let mut writer = BufWriter::new(file.as_file_mut());
    encode_png(frame, &mut writer)?;
    writer.flush().map_err(|e| e.to_string())?;
    drop(writer);
    // Only the exact path from the native save dialog can have received
    // overwrite confirmation. Never replace a file after adding a suffix.
    if explicit {
        file.persist(&path)
    } else {
        file.persist_noclobber(&path)
    }
    .map_err(|e| e.error.to_string())?;
    Ok(path)
}

impl Workspace {
    pub(crate) fn screenshot(
        &mut self,
        action: Screenshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.screenshot_task.is_some() || !matches!(self.overlay, Overlay::None) {
            return;
        }
        let Some(frame) = self
            .active_tab()
            .filter(|t| t.challenge.is_none())
            .and_then(|t| t.frame.clone())
        else {
            self.report_notice("当前没有可截图的画面", NOTICE_LIFETIME, window, cx);
            cx.notify();
            return;
        };
        self.release_input();
        self.screenshot_task = Some(action);
        cx.notify();
        if action == Screenshot::Copy {
            // Keep the frame captured by the click even if the user immediately
            // switches to the app where they intend to paste it.
            let task = cx.background_executor().spawn(async move {
                let mut bytes = Vec::new();
                encode_png(&frame, &mut bytes)?;
                clipboard_image(bytes)
            });
            cx.spawn_in(window, async move |this, cx| {
                let result = task.await;
                this.update_in(cx, |s, w, cx| {
                    s.screenshot_task = None;
                    cx.notify();
                    match result {
                        Ok(item) => {
                            if let Some(item) = item {
                                cx.write_to_clipboard(item);
                            }
                            s.report_notice("截图已复制到剪贴板", NOTICE_LIFETIME, w, cx);
                        }
                        Err(error) => s.report_error(format!("截图复制失败 · {error}")),
                    }
                })
                .ok();
            })
            .detach();
            return;
        }

        let home = std::env::home_dir().unwrap_or_else(|| PathBuf::from("."));
        let pictures = home.join("Pictures");
        let directory = if pictures.is_dir() { pictures } else { home };
        let name = glib::DateTime::now_local()
            .and_then(|d| d.format("inm-%Y%m%d-%H%M%S.png"))
            .map(|s| s.to_string())
            .unwrap_or_else(|_| "inm.png".into());
        let selected = cx.prompt_for_new_path(&directory, Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            let result = match selected.await {
                Ok(Ok(Some(path))) => {
                    cx.background_executor()
                        .spawn(async move { save_png(&frame, path).map(Some) })
                        .await
                }
                Ok(Ok(None)) | Err(_) => Ok(None),
                Ok(Err(e)) => Err(e.to_string()),
            };
            this.update_in(cx, |s, w, cx| {
                s.screenshot_task = None;
                match result {
                    Ok(Some(path)) => s.report_notice(
                        format!(
                            "截图已保存 · {}",
                            path.file_name().unwrap_or_default().to_string_lossy()
                        ),
                        NOTICE_LIFETIME,
                        w,
                        cx,
                    ),
                    Ok(None) => {}
                    Err(e) => s.report_error(format!("截图保存失败 · {e}")),
                }
                cx.notify()
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inferred_extension_never_overwrites_an_unconfirmed_file() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("guest.png");
        std::fs::write(&original, "keep").unwrap();
        let frame = RenderImage::new(smallvec::smallvec![image::Frame::new(
            image::RgbaImage::new(1, 1)
        )]);
        assert!(save_png(&frame, dir.path().join("guest")).is_err());
        assert_eq!(std::fs::read(original).unwrap(), b"keep");
    }
}
