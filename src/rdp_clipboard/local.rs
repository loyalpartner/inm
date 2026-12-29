//! OS clipboard integration runs only on user gestures. Conversion and staging
//! run separately, before the final focus and generation check.
use super::{IMAGE_LIMIT, INVALID_IMAGE, Kind, Offer, Received, Staged, files};
use ironrdp_cliprdr_format::bitmap;
use std::{io::Cursor, path::PathBuf};

pub(crate) enum Local {
    Text(String),
    Image(Vec<u8>),
    Files(Vec<PathBuf>),
}
pub(crate) enum Output {
    Text(String),
    Png(Vec<u8>),
    Files(Staged),
}

fn png(bytes: Vec<u8>) -> Result<Vec<u8>, &'static str> {
    if bytes.len() > IMAGE_LIMIT {
        return Err(INVALID_IMAGE);
    }
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| INVALID_IMAGE)?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(64 * 1024 * 1024);
    limits.max_image_width = Some(10000);
    limits.max_image_height = Some(10000);
    reader.limits(limits);
    let image = reader.decode().map_err(|_| INVALID_IMAGE)?;
    if u64::from(image.width()) * u64::from(image.height()) * 4 + 124 > IMAGE_LIMIT as u64 {
        return Err(INVALID_IMAGE);
    }
    let rgba = image.into_rgba8();
    let mut result = Vec::new();
    use image::ImageEncoder;
    image::codecs::png::PngEncoder::new(&mut result)
        .write_image(
            &rgba,
            rgba.width(),
            rgba.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|_| INVALID_IMAGE)?;
    if result.len() > IMAGE_LIMIT {
        return Err(INVALID_IMAGE);
    }
    Ok(result)
}

impl Local {
    pub fn read(cx: &mut gpui::App) -> Result<Self, &'static str> {
        #[cfg(all(target_os = "macos", not(test)))]
        if let Some(files) = mac::read(&objc2_app_kit::NSPasteboard::generalPasteboard())? {
            return Ok(Self::Files(files));
        }
        #[cfg(all(target_os = "linux", not(test)))]
        if let Some(local) = linux::read()? {
            return Ok(local);
        }
        const EMPTY: &str = "剪贴板里没有可粘贴的文本、图片或文件";
        let item = cx.read_from_clipboard().ok_or(EMPTY)?;
        if let Some(text) = item.text() {
            return Ok(Self::Text(text));
        }
        item.into_entries()
            .find_map(|entry| match entry {
                gpui::ClipboardEntry::Image(image) => Some(Self::Image(image.bytes)),
                _ => None,
            })
            .ok_or(EMPTY)
    }
    pub fn prepare(self) -> Result<Offer, &'static str> {
        match self {
            Self::Text(t) => Offer::text(t),
            Self::Image(bytes) => {
                let png = png(bytes)?;
                let dib = bitmap::png_to_cf_dib(&png).map_err(|_| INVALID_IMAGE)?;
                Ok(Offer::Image { png, dib })
            }
            Self::Files(paths) => files::read(paths).map(Offer::Files),
        }
    }
}

impl Output {
    pub fn prepare(data: Received) -> Result<Self, &'static str> {
        match data {
            Received::Text(t) => Ok(Self::Text(t)),
            Received::Image(kind, bytes) => {
                let bytes = match kind {
                    Kind::Png => png(bytes)?,
                    Kind::Dib => bitmap::dib_to_png(&bytes).map_err(|_| INVALID_IMAGE)?,
                    Kind::DibV5 => bitmap::dibv5_to_png(&bytes).map_err(|_| INVALID_IMAGE)?,
                    _ => return Err(INVALID_IMAGE),
                };
                if bytes.len() > IMAGE_LIMIT {
                    return Err(INVALID_IMAGE);
                }
                Ok(Self::Png(bytes))
            }
            Received::Files(data) => files::stage(data).map(Self::Files),
        }
    }

    pub fn publish(
        self,
        cx: &mut gpui::App,
        staged: &mut Option<Staged>,
    ) -> Result<String, &'static str> {
        match self {
            Self::Text(text) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                Ok("已复制到本机".into())
            }
            Self::Png(bytes) => {
                if let Some(item) = crate::screenshot::clipboard_image(bytes)
                    .map_err(|_| "无法写入本机图片剪贴板")?
                {
                    cx.write_to_clipboard(item);
                }
                Ok("图片已复制到本机".into())
            }
            Self::Files(batch) => {
                #[cfg(all(target_os = "macos", not(test)))]
                mac::write(
                    &objc2_app_kit::NSPasteboard::generalPasteboard(),
                    &batch.paths,
                )?;
                #[cfg(all(target_os = "linux", not(test)))]
                linux::write(&batch.paths)?;
                let count = batch.paths.len();
                *staged = Some(batch);
                Ok(format!("已复制 {count} 个文件，请在退出 inm 前粘贴"))
            }
        }
    }
}

pub(crate) fn revision() -> isize {
    #[cfg(all(target_os = "macos", not(test)))]
    {
        objc2_app_kit::NSPasteboard::generalPasteboard().changeCount()
    }
    #[cfg(any(not(target_os = "macos"), test))]
    {
        0
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use objc2::{rc::Retained, runtime::ProtocolObject};
    use objc2_app_kit::{NSPasteboard, NSPasteboardWriting};
    use objc2_foundation::{NSArray, NSString, NSURL};
    use std::path::PathBuf;

    const INVALID: &str = "仅支持本机文件，请在 Finder 中重新复制";
    pub(super) fn read(board: &NSPasteboard) -> Result<Option<Vec<PathBuf>>, &'static str> {
        let Some(items) = board.pasteboardItems() else {
            return Ok(None);
        };
        let ty = NSString::from_str("public.file-url");
        let mut paths = Vec::new();
        for item in items.iter() {
            let Some(value) = item.stringForType(&ty) else {
                continue;
            };
            let url = NSURL::URLWithString(&value).ok_or(INVALID)?;
            if !url.isFileURL()
                || url
                    .host()
                    .is_some_and(|h| !h.is_empty() && h.to_string() != "localhost")
            {
                return Err(INVALID);
            }
            paths.push(
                url.to_file_path()
                    .filter(|p| p.is_absolute())
                    .ok_or(INVALID)?,
            );
        }
        if paths.is_empty() {
            return Ok(None);
        }
        if paths.len() != items.len() {
            return Err(INVALID);
        }
        Ok(Some(paths))
    }

    pub(super) fn write(board: &NSPasteboard, paths: &[PathBuf]) -> Result<(), &'static str> {
        let objects = paths
            .iter()
            .map(|p| NSURL::from_file_path(p).map(ProtocolObject::from_retained))
            .collect::<Option<Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>>>>()
            .ok_or(INVALID)?;
        board.clearContents();
        board
            .writeObjects(&NSArray::from_retained_slice(&objects))
            .then_some(())
            .ok_or("无法写入 Finder 剪贴板")
    }

    #[test]
    #[ignore = "requires a macOS pasteboard server"]
    fn private_pasteboard_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let paths = vec![
            dir.path().join("中文 空格 #1.txt"),
            dir.path().join("two.png"),
        ];
        for path in &paths {
            std::fs::write(path, b"sample").unwrap();
        }
        let board = NSPasteboard::pasteboardWithUniqueName();
        write(&board, &paths).unwrap();
        let selected = read(&board).unwrap().unwrap();
        assert_eq!(selected, paths);
        let files = super::files::read(selected).unwrap();
        assert_eq!(files.len(), 2);
        assert!(files.iter().all(|f| f.bytes == b"sample"));
        board.clearContents();
    }
}

#[cfg(all(target_os = "linux", not(test)))]
mod linux {
    use super::Local;
    use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, percent_encode};
    use std::{
        io::{Read, Write},
        os::unix::ffi::{OsStrExt, OsStringExt},
        path::PathBuf,
        process::{Command, Stdio},
    };
    const ERROR: &str = "文件剪贴板需要 wl-clipboard 或 xclip";

    fn tool(read: bool, mime: &str) -> Command {
        let mut cmd = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            let mut c = Command::new(if read { "wl-paste" } else { "wl-copy" });
            if read {
                c.arg("--no-newline");
            }
            c.args(["--type", mime]);
            c
        } else {
            let mut c = Command::new("xclip");
            c.args([
                "-selection",
                "clipboard",
                "-t",
                mime,
                if read { "-o" } else { "-i" },
            ]);
            c
        };
        cmd.stderr(Stdio::null());
        cmd
    }

    pub fn read() -> Result<Option<Local>, &'static str> {
        let Ok(mut child) = tool(true, "text/uri-list").stdout(Stdio::piped()).spawn() else {
            return Ok(None);
        };
        let mut raw = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .take(65537)
            .read_to_string(&mut raw)
            .map_err(|_| ERROR)?;
        if raw.len() > 65536 {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ERROR);
        }
        if !child.wait().is_ok_and(|s| s.success()) || raw.is_empty() {
            return Ok(None);
        }
        let mut paths = Vec::new();
        for line in raw.lines().filter(|l| !l.is_empty() && !l.starts_with('#')) {
            let Some(uri) = line.strip_prefix("file://").filter(|p| p.starts_with('/')) else {
                return Ok(None);
            };
            paths.push(PathBuf::from(std::ffi::OsString::from_vec(
                percent_decode_str(uri).collect(),
            )));
        }
        Ok((!paths.is_empty()).then_some(Local::Files(paths)))
    }

    pub fn write(paths: &[PathBuf]) -> Result<(), &'static str> {
        let mut child = tool(false, "text/uri-list")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .map_err(|_| ERROR)?;
        let mut pipe = child.stdin.take().unwrap();
        for p in paths {
            const ESCAPE: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
                .remove(b'/')
                .remove(b'.')
                .remove(b'-')
                .remove(b'_');
            let uri = percent_encode(p.as_os_str().as_bytes(), ESCAPE);
            write!(pipe, "file://{uri}\r\n").map_err(|_| ERROR)?;
        }
        drop(pipe);
        child
            .wait()
            .ok()
            .filter(|s| s.success())
            .map(|_| ())
            .ok_or(ERROR)
    }
}
