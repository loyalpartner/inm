//! CLIPRDR is scoped to an explicit command on the focused desktop. The
//! protocol worker cannot inspect the OS clipboard or open arbitrary paths.
mod files;
mod local;
pub(crate) use files::{MAX_FILES, Progress, Staged};
use futures::channel::oneshot;
use ironrdp_client::rdp::{RdpInputEvent, RdpInputSender};
use ironrdp_cliprdr::pdu::{ClipboardFormatName, FileDescriptor};
use ironrdp_cliprdr::{
    backend::{ClipboardMessage as Message, CliprdrBackend, CliprdrBackendFactory},
    pdu::{
        ClipboardFormat, ClipboardFormatId, ClipboardGeneralCapabilityFlags, FileContentsRequest,
        FileContentsResponse, FormatDataRequest, FormatDataResponse, LockDataId,
        OwnedFormatDataResponse,
    },
};
use ironrdp_pdu::input::fast_path::{FastPathInputEvent::KeyboardEvent, KeyboardFlags};
pub(crate) use local::{Local, Output, revision};
use smallvec::smallvec;
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

const TEXT: ClipboardFormatId = ClipboardFormatId::CF_UNICODETEXT;
const MAX_BYTES: usize = 1024 * 1024;
const BUSY: &str = "请等待上一次剪贴板操作完成";
const DIB: ClipboardFormatId = ClipboardFormatId::CF_DIB;
const DIBV5: ClipboardFormatId = ClipboardFormatId::CF_DIBV5;
const IMAGE_LIMIT: usize = 32 * 1024 * 1024;
const NO_FILES: &str = "服务器未启用剪贴板文件传输";
const DISCONNECTED: &str = "远程剪贴板已断开";
const INVALID_IMAGE: &str = "图片格式无效或超过 32 MiB 限制";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Text,
    Png,
    Dib,
    DibV5,
    Files,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Received {
    Text(String),
    Image(Kind, Vec<u8>),
    Files(Vec<files::File>),
}

pub(crate) enum Offer {
    Text(Zeroizing<String>),
    Image { png: Vec<u8>, dib: Vec<u8> },
    Files(Vec<files::File>),
}

impl Offer {
    pub fn text(text: String) -> Result<Self, &'static str> {
        // The limit applies to the LF-normalized UTF-8 selection, including
        // when round-tripping Windows CRLF through a UTF-16 wire format.
        if text.len() > 2 * MAX_BYTES {
            return Err("文本超过 1 MiB 限制");
        }
        let text = text.replace("\r\n", "\n");
        if text.is_empty() || text.contains('\0') || text.len() > MAX_BYTES {
            return Err("仅支持不超过 1 MiB 的非空纯文本");
        }
        Ok(Self::Text(Zeroizing::new(text.replace('\n', "\r\n"))))
    }
    fn advertise(&self) -> Message {
        match self {
            Self::Text(_) => Message::SendInitiateCopy(vec![ClipboardFormat::new(TEXT)]),
            Self::Image { .. } => Message::SendInitiateCopy(vec![
                ClipboardFormat::new(png_id()).with_name(ClipboardFormatName::new_static("PNG")),
                ClipboardFormat::new(DIB),
            ]),
            Self::Files(files) => {
                Message::SendInitiateFileCopy(files.iter().map(files::File::descriptor).collect())
            }
        }
    }
    fn data(&self, id: ClipboardFormatId) -> OwnedFormatDataResponse {
        match self {
            Self::Text(t) if id == TEXT => OwnedFormatDataResponse::new_unicode_string(t),
            Self::Image { png, .. } if id == png_id() => {
                OwnedFormatDataResponse::new_data(png.clone())
            }
            Self::Image { dib, .. } if id == DIB => OwnedFormatDataResponse::new_data(dib.clone()),
            _ => OwnedFormatDataResponse::new_error(),
        }
    }
}

fn png_id() -> ClipboardFormatId {
    ClipboardFormatId::new(0xc101)
}

fn choose(formats: &[ClipboardFormat]) -> Option<(Kind, ClipboardFormatId)> {
    let named = |name: &str| {
        formats
            .iter()
            .find(|f| {
                f.name()
                    .is_some_and(|n| n.value().eq_ignore_ascii_case(name))
            })
            .map(|f| f.id())
    };
    let has = |id| formats.iter().any(|f| f.id() == id);
    if let Some(id) = named(ClipboardFormatName::FILE_LIST.value()) {
        Some((Kind::Files, id))
    } else if let Some(id) = named("PNG").or_else(|| named("image/png")) {
        Some((Kind::Png, id))
    } else if has(DIBV5) {
        Some((Kind::DibV5, DIBV5))
    } else if has(DIB) {
        Some((Kind::Dib, DIB))
    } else if has(TEXT) {
        Some((Kind::Text, TEXT))
    } else {
        None
    }
}

type Transfer = Result<Option<Received>, &'static str>;
type Reply = oneshot::Sender<Transfer>;

#[derive(Default)]
struct State {
    ready: bool,
    // Only one request per direction can be on the wire. Responses do not
    // carry an ID, so a cancelled request must still consume its reply.
    copy: Option<Reply>,
    awaiting_data: Option<Kind>,
    files_enabled: bool,
    download: Option<files::Download>,
    upload: files::Coverage,
    paste: Option<Reply>,
    awaiting_ack: bool,
    offer: Option<Offer>,
    // Physical Ctrl+C may be a terminal interrupt. It has no pending
    // protocol request until Windows advertises a new clipboard format.
    observer: Option<Reply>,
}

#[derive(Clone)]
pub struct Clipboard {
    input: RdpInputSender,
    state: Arc<Mutex<State>>,
}

impl std::fmt::Debug for Clipboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RdpClipboard")
    }
}
ironrdp_core::impl_as_any!(Clipboard);

fn shortcut(input: &RdpInputSender, code: u8) -> Result<(), &'static str> {
    let down = KeyboardFlags::empty();
    let up = KeyboardFlags::RELEASE;
    input
        .try_send(RdpInputEvent::FastPath(smallvec![
            KeyboardEvent(down, 0x1d),
            KeyboardEvent(down, code),
            KeyboardEvent(up, code),
            KeyboardEvent(up, 0x1d)
        ]))
        .map_err(|_| "远程输入不可用")
}

impl Clipboard {
    pub fn new(input: RdpInputSender) -> Self {
        Self {
            input,
            state: Arc::default(),
        }
    }

    pub fn cancel(&self) {
        let mut s = self.state.lock().unwrap();
        s.offer = None;
        s.download = None;
        s.paste = None;
        s.copy = None;
        s.observer = None;
    }

    /// Watch one physical Ctrl+C without injecting another key sequence.
    /// Explicit commands can always supersede an unfulfilled observation.
    pub fn observe_copy(&self) -> Option<oneshot::Receiver<Transfer>> {
        let mut s = self.state.lock().unwrap();
        if !s.ready || s.copy.is_some() || s.awaiting_data.is_some() || s.awaiting_ack {
            return None;
        }
        let (tx, rx) = oneshot::channel();
        // Supersede any previous paste offer along with its expiry task.
        s.offer = None;
        s.observer = Some(tx);
        Some(rx)
    }

    #[cfg(test)]
    pub fn is_offering_image(&self) -> bool {
        matches!(self.state.lock().unwrap().offer, Some(Offer::Image { .. }))
    }

    #[cfg(test)]
    pub fn offering_files(&self) -> bool {
        matches!(self.state.lock().unwrap().offer, Some(Offer::Files(_)))
    }

    // Keep watching while a copy is waiting for its format list. A transient
    // lock contention must not block the GPUI thread on a large image copy.
    pub fn file_progress(&self) -> Option<Progress> {
        let Ok(s) = self.state.try_lock() else {
            return Some(Progress::Pending);
        };
        if let Some(d) = &s.download {
            return Some(d.progress());
        }
        if let Some(Offer::Files(files)) = &s.offer {
            let total = files.iter().map(|f| f.bytes.len() as u64).sum();
            let sent = s.upload.bytes();
            return (sent < total).then_some(Progress::Sending { sent, total });
        }
        if s.copy.is_some() && s.awaiting_data == Some(Kind::Files) {
            return Some(Progress::Receiving {
                received: 0,
                total: None,
            });
        }
        (s.copy.is_some() || s.observer.is_some()).then_some(Progress::Pending)
    }

    pub fn receiving(&self) -> bool {
        let s = self.state.lock().unwrap();
        s.awaiting_data.is_some() || s.download.is_some()
    }

    /// None copies the remote selection. Some offers a bounded local snapshot.
    pub fn transfer(
        &self,
        offer: Option<Offer>,
    ) -> Result<oneshot::Receiver<Transfer>, &'static str> {
        let mut s = self.state.lock().unwrap();
        if !s.ready {
            return Err("远程剪贴板尚未就绪或已被服务器禁用");
        }
        if s.copy.is_none() && s.paste.is_none() && (s.awaiting_data.is_some() || s.awaiting_ack) {
            return Err("正在等待服务器完成上一次传输，长时间无响应时请重新连接");
        }
        if s.copy.is_some() || s.paste.is_some() {
            return Err(BUSY);
        }
        let (tx, rx) = oneshot::channel();
        s.offer = None;
        if let Some(offer) = offer {
            if matches!(offer, Offer::Files(_)) && !s.files_enabled {
                return Err(NO_FILES);
            }
            self.input
                .send_clipboard(offer.advertise())
                .map_err(|_| DISCONNECTED)?;
            s.upload = files::Coverage::default();
            s.offer = Some(offer);
            s.paste = Some(tx);
            s.awaiting_ack = true;
        } else {
            shortcut(&self.input, 0x2e)?;
            s.copy = Some(tx);
        }
        s.observer = None;
        Ok(rx)
    }
}

impl CliprdrBackendFactory for Clipboard {
    fn build_cliprdr_backend(&self) -> Box<dyn CliprdrBackend> {
        *self.state.lock().unwrap() = State::default();
        Box::new(self.clone())
    }
}

impl CliprdrBackend for Clipboard {
    fn max_message_size(&self) -> Option<usize> {
        Some(IMAGE_LIMIT + 1024)
    }
    fn temporary_directory(&self) -> &str {
        ""
    }
    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED
            | ClipboardGeneralCapabilityFlags::FILECLIP_NO_FILE_PATHS
    }
    fn on_process_negotiated_capabilities(&mut self, flags: ClipboardGeneralCapabilityFlags) {
        self.state.lock().unwrap().files_enabled =
            flags.contains(ClipboardGeneralCapabilityFlags::STREAM_FILECLIP_ENABLED);
    }
    fn on_ready(&mut self) {}
    fn on_request_format_list(&mut self) {
        let mut s = self.state.lock().unwrap();
        *s = State {
            files_enabled: s.files_enabled,
            ..State::default()
        };
        let _ = self.input.send_clipboard(Message::SendInitiateCopy(vec![]));
    }
    fn on_format_list_response(&mut self, ok: bool) {
        let mut s = self.state.lock().unwrap();
        if !s.awaiting_ack {
            s.ready = ok;
            return;
        }
        s.awaiting_ack = false;
        if let Some(tx) = s.paste.take() {
            let result = if ok && !tx.is_canceled() && s.offer.is_some() {
                shortcut(&self.input, 0x2f).map(|_| None)
            } else {
                Err("远程桌面未接受粘贴")
            };
            if result.is_err() {
                s.offer = None
            }
            let _ = tx.send(result);
        }
    }
    fn on_remote_copy(&mut self, formats: &[ClipboardFormat]) {
        let mut s = self.state.lock().unwrap();
        s.offer = None;
        if s.download.is_some() || s.awaiting_data.is_some() {
            s.finish(Err("远程剪贴板已更改，请重新复制"));
            return;
        }
        let Some(tx) = s.copy.take().or_else(|| s.observer.take()) else {
            return;
        };
        if tx.is_canceled() {
            return;
        }
        let Some((kind, id)) = choose(formats) else {
            let _ = tx.send(Err("请选择文本、图片或普通文件"));
            return;
        };
        if kind == Kind::Files && !s.files_enabled {
            let _ = tx.send(Err(NO_FILES));
            return;
        }
        if self
            .input
            .send_clipboard(Message::SendInitiatePaste(id))
            .is_ok()
        {
            s.awaiting_data = Some(kind);
            s.copy = Some(tx);
        }
    }

    fn on_format_data_request(&mut self, req: FormatDataRequest) {
        let s = self.state.lock().unwrap();
        let response = s
            .offer
            .as_ref()
            .map(|o| o.data(req.format))
            .unwrap_or_else(OwnedFormatDataResponse::new_error);
        let _ = self.input.send_clipboard(Message::SendFormatData(response));
    }

    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        let mut s = self.state.lock().unwrap();
        let Some(kind) = s.awaiting_data.take() else {
            return;
        };
        if s.copy.is_none() {
            return;
        }
        let data = response.data();
        let result = if response.is_error() {
            Err("远程桌面无法提供所选内容")
        } else if kind == Kind::Text {
            if data.len() > 4 * MAX_BYTES + 2 || !data.len().is_multiple_of(2) {
                Err("远程文本过大或格式无效")
            } else {
                response
                    .to_unicode_string()
                    .ok()
                    .map(|s| s.replace("\r\n", "\n"))
                    .filter(|s| !s.is_empty() && s.len() <= MAX_BYTES)
                    .map(|s| Some(Received::Text(s)))
                    .ok_or("远程文本为空、过大或无效")
            }
        } else if kind == Kind::Files {
            Err("无法读取远程文件列表")
        } else if data.is_empty() || data.len() > IMAGE_LIMIT {
            Err(INVALID_IMAGE)
        } else {
            Ok(Some(Received::Image(
                kind,
                response.into_data().into_owned(),
            )))
        };
        s.finish(result);
    }

    fn on_remote_file_list(&mut self, files: &[FileDescriptor], lock: Option<u32>) {
        let mut s = self.state.lock().unwrap();
        if s.awaiting_data != Some(Kind::Files) {
            return;
        }
        s.awaiting_data = None;
        if s.copy.is_none() {
            return;
        }
        match files::Download::new(files, lock) {
            Ok(d) => {
                s.download = Some(d);
                s.request_next(&self.input);
            }
            Err(e) => s.finish(Err(e)),
        }
    }

    fn on_file_contents_request(&mut self, req: FileContentsRequest) {
        let mut s = self.state.lock().unwrap();
        let index = req.index as usize;
        let mut offset = None;
        let response = match &s.offer {
            Some(Offer::Files(files)) if req.data_id.is_none() && index < files.len() => {
                let response = files[index].serve(&req);
                if req.flags == ironrdp_cliprdr::pdu::FileContentsFlags::RANGE
                    && !response.is_error()
                {
                    let base: u64 = files[..index].iter().map(|f| f.bytes.len() as u64).sum();
                    offset = Some(base + req.position);
                }
                response
            }
            _ => FileContentsResponse::new_error(req.stream_id),
        };
        let len = response.data().len() as u64;
        if self
            .input
            .send_clipboard(Message::SendFileContentsResponse(response))
            .is_ok()
            && let Some(start) = offset
        {
            s.upload.add(start..start + len);
        }
    }

    fn on_file_contents_response(&mut self, response: FileContentsResponse<'_>) {
        let mut s = self.state.lock().unwrap();
        let Some(download) = s.download.as_mut() else {
            return;
        };
        match download.accept(&response) {
            Ok(true) => s.request_next(&self.input),
            Ok(false) => (),
            Err(e) => s.finish(Err(e)),
        }
    }
    fn on_lock(&mut self, _: LockDataId) {}
    fn on_unlock(&mut self, _: LockDataId) {}
}

impl State {
    fn finish(&mut self, result: Transfer) {
        self.download = None;
        if let Some(tx) = self.copy.take() {
            let _ = tx.send(result);
        }
    }

    fn request_next(&mut self, input: &RdpInputSender) {
        let Some(d) = self.download.as_mut() else {
            return;
        };
        match d.next() {
            Ok(Some(req)) => {
                if input
                    .send_clipboard(Message::SendFileContentsRequest(req))
                    .is_err()
                {
                    self.finish(Err(DISCONNECTED));
                }
            }
            Ok(None) => {
                let files = self.download.take().unwrap().into_files();
                self.finish(Ok(Some(Received::Files(files))));
            }
            Err(e) => self.finish(Err(e)),
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use ironrdp_client::{
        config::{ConfigBuilder, Destination},
        output_channel::output_channel,
        rdp::RdpClient,
    };
    use ironrdp_pdu::rdp::capability_sets::MajorPlatformType;

    pub(crate) fn fixture() -> (RdpClient, Clipboard) {
        // Retain the client to exercise the real ordered channel, without
        // starting it or accessing the OS pasteboard.
        let config = ConfigBuilder::new()
            .with_destination(Destination::from_parts("localhost", 3389))
            .with_client_build(1)
            .with_client_name("test")
            .with_client_dir("/")
            .with_platform(MajorPlatformType::UNIX)
            .with_username("fixture")
            .with_password("fixture")
            .build()
            .unwrap();
        let client = RdpClient::new(config, output_channel(8).0);
        let mut backend = Clipboard::new(client.input_sender());
        assert!(backend.transfer(None).is_err());
        backend.on_request_format_list();
        backend.on_format_list_response(true);
        (client, backend)
    }

    #[test]
    fn only_explicit_copy_accepts_unicode_and_converts_line_endings() {
        let (_client, mut clip) = fixture();
        let formats = [ClipboardFormat::new(TEXT)];
        clip.on_remote_copy(&formats);
        assert!(!clip.receiving());
        let mut response = clip.transfer(None).unwrap();
        clip.on_remote_copy(&formats);
        clip.on_format_data_response(FormatDataResponse::new_unicode_string("甲\r\n乙 🖥"));
        assert_eq!(
            response.try_recv().unwrap().unwrap().unwrap().unwrap(),
            Received::Text("甲\n乙 🖥".into())
        );
        let mut failed = clip.transfer(None).unwrap();
        clip.on_remote_copy(&formats);
        clip.on_format_data_response(FormatDataResponse::new_data(vec![1, 2, 3]));
        assert!(failed.try_recv().unwrap().unwrap().is_err());
    }

    #[test]
    fn physical_copy_never_blocks_an_explicit_command_while_waiting_for_formats() {
        let (_client, mut clip) = fixture();
        let mut pending = clip.observe_copy().unwrap();
        let mut copy = clip.transfer(None).unwrap();
        assert!(pending.try_recv().is_err());
        assert!(clip.observe_copy().is_none());
        clip.on_remote_copy(&[ClipboardFormat::new(TEXT)]);
        clip.on_format_data_response(FormatDataResponse::new_unicode_string("explicit"));
        assert_eq!(
            copy.try_recv().unwrap(),
            Some(Ok(Some(Received::Text("explicit".into()))))
        );

        let mut pending = clip.observe_copy().unwrap();
        let mut paste = clip
            .transfer(Some(Offer::text("local".into()).unwrap()))
            .unwrap();
        assert!(pending.try_recv().is_err());
        assert!(clip.observe_copy().is_none());
        clip.on_format_list_response(true);
        assert_eq!(paste.try_recv().unwrap(), Some(Ok(None)));
        let mut pending = clip.observe_copy().unwrap();
        assert!(clip.state.lock().unwrap().offer.is_none());
        clip.cancel();
        assert!(pending.try_recv().is_err());
    }

    #[test]
    fn cancelled_copy_or_paste_cannot_complete_a_new_transfer() {
        let (_client, mut clip) = fixture();
        let mut cancelled = clip.transfer(None).unwrap();
        clip.on_remote_copy(&[ClipboardFormat::new(TEXT)]);
        clip.cancel();
        assert!(cancelled.try_recv().is_err());
        assert!(clip.transfer(None).is_err());
        clip.on_format_data_response(FormatDataResponse::new_unicode_string("late"));
        let mut paste = clip
            .transfer(Some(Offer::text("a\nb\r\nc".into()).unwrap()))
            .unwrap();
        assert_eq!(
            match clip.state.lock().unwrap().offer.as_ref().unwrap() {
                Offer::Text(t) => t.as_str(),
                _ => panic!(),
            },
            "a\r\nb\r\nc"
        );
        clip.cancel();
        clip.on_format_list_response(true);
        assert!(paste.try_recv().is_err());
        assert!(clip.state.lock().unwrap().offer.is_none());
        let mut paste = clip
            .transfer(Some(Offer::text("valid".into()).unwrap()))
            .unwrap();
        clip.on_format_list_response(true);
        assert_eq!(paste.try_recv().unwrap(), Some(Ok(None)));
        assert!(Offer::text("too\0short".into()).is_err());
        assert!(Offer::text("x".repeat(MAX_BYTES + 1)).is_err());
    }
}

#[cfg(test)]
mod media_tests {
    use super::*;
    use tests::fixture;

    #[test]
    fn png_and_windows_bitmap_preserve_colors_and_dimensions() {
        use image::ImageEncoder;
        let mut bytes = Vec::new();
        let pixels = [
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 64, 32, 16, 255,
        ];
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(&pixels, 2, 2, image::ExtendedColorType::Rgba8)
            .unwrap();
        let offer = Local::Image(bytes.clone()).prepare().unwrap();
        let Message::SendInitiateCopy(formats) = offer.advertise() else {
            panic!()
        };
        assert_eq!(choose(&formats), Some((Kind::Png, png_id())));
        assert!(offer.data(TEXT).is_error());
        for (kind, wire) in [
            (Kind::Png, offer.data(png_id()).data().to_vec()),
            (Kind::Dib, offer.data(DIB).data().to_vec()),
            (
                Kind::DibV5,
                ironrdp_cliprdr_format::bitmap::png_to_cf_dibv5(&bytes).unwrap(),
            ),
        ] {
            let Output::Png(data) = Output::prepare(Received::Image(kind, wire)).unwrap() else {
                panic!()
            };
            assert_eq!(
                image::load_from_memory(&data)
                    .unwrap()
                    .into_rgba8()
                    .as_raw(),
                &pixels
            );
        }
        assert!(Local::Image(vec![0, 1, 2]).prepare().is_err());
        assert!(Output::prepare(Received::Image(Kind::Dib, vec![0; 16])).is_err());
    }

    #[test]
    fn files_require_negotiation_and_copy_gesture_and_expire_on_cancel() {
        let (_client, mut clip) = fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("example.txt");
        std::fs::write(&path, b"snapshot").unwrap();
        let local = || Local::Files(vec![path.clone()]).prepare().unwrap();
        assert!(clip.transfer(Some(local())).is_err());
        let flags = clip.client_capabilities();
        clip.on_process_negotiated_capabilities(flags);
        clip.on_request_format_list();
        clip.on_format_list_response(true);
        let mut ack = clip.transfer(Some(local())).unwrap();
        clip.on_format_list_response(true);
        assert_eq!(ack.try_recv().unwrap(), Some(Ok(None)));
        std::fs::write(&path, b"changed").unwrap();
        {
            let state = clip.state.lock().unwrap();
            let offer = state.offer.as_ref().unwrap();
            let Message::SendInitiateFileCopy(list) = offer.advertise() else {
                panic!()
            };
            assert_eq!(list[0].name, "example.txt");
            assert_eq!(list[0].file_size, Some(8));
            let Offer::Files(files) = offer else { panic!() };
            assert_eq!(files[0].bytes, b"snapshot");
        }
        clip.cancel();
        assert!(clip.state.lock().unwrap().offer.is_none());
        let formats = [
            ClipboardFormat::new(TEXT),
            ClipboardFormat::new(ClipboardFormatId::new(0xc011))
                .with_name(ClipboardFormatName::FILE_LIST),
        ];
        clip.on_remote_copy(&formats);
        assert!(!clip.receiving());
        let mut rx = clip.transfer(None).unwrap();
        clip.on_remote_copy(&formats);
        clip.on_remote_file_list(&[FileDescriptor::new("empty").with_file_size(0)], None);
        let Some(Ok(Some(Received::Files(files)))) = rx.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(files[0].name, "empty");
        let mut rx = clip.transfer(None).unwrap();
        clip.on_remote_copy(&formats);
        clip.on_remote_file_list(&[FileDescriptor::new("later").with_file_size(300)], None);
        assert!(clip.receiving());
        clip.on_remote_copy(&[ClipboardFormat::new(TEXT)]);
        assert!(rx.try_recv().unwrap().unwrap().is_err());
        assert!(!clip.receiving());
    }
}

#[cfg(test)]
mod transfer_regressions {
    use super::*;
    use ironrdp_cliprdr::pdu::FileContentsFlags;

    #[test]
    fn clipboard_text_limit_is_applied_after_crlf_normalization() {
        let (_client, mut clip) = tests::fixture();
        let first = "\n".repeat(MAX_BYTES);
        let crlf = first.replace('\n', "\r\n");
        for original in [&first, &crlf] {
            let offer = Offer::text(original.clone()).unwrap();
            let mut copy = clip.transfer(None).unwrap();
            clip.on_remote_copy(&[ClipboardFormat::new(TEXT)]);
            clip.on_format_data_response(offer.data(TEXT));
            assert!(
                matches!(copy.try_recv().unwrap(),Some(Ok(Some(Received::Text(s)))) if s == first)
            );
        }
        let mut copy = clip.transfer(None).unwrap();
        clip.on_remote_copy(&[ClipboardFormat::new(TEXT)]);
        clip.on_format_data_response(FormatDataResponse::new_unicode_string(
            &"a".repeat(MAX_BYTES + 1),
        ));
        assert!(copy.try_recv().unwrap().unwrap().is_err());
    }

    #[test]
    fn clipboard_progress_counts_distinct_ranges_and_excludes_size_queries() {
        let (_client, mut clip) = tests::fixture();
        clip.on_process_negotiated_capabilities(clip.client_capabilities());
        let files = vec![
            files::File {
                name: "a".into(),
                bytes: vec![0; 8],
            },
            files::File {
                name: "b".into(),
                bytes: vec![0; 4],
            },
        ];
        let _ack = clip.transfer(Some(Offer::Files(files))).unwrap();
        clip.on_format_list_response(true);
        let request = FileContentsRequest {
            stream_id: 123,
            index: 0,
            flags: FileContentsFlags::SIZE,
            position: 0,
            requested_size: 8,
            data_id: None,
        };
        clip.on_file_contents_request(request.clone());
        assert_eq!(
            clip.file_progress(),
            Some(Progress::Sending { sent: 0, total: 12 })
        );
        for (index, position, requested_size, expected) in [
            (1, 0, 3, 3),
            (1, 0, 3, 3),
            (0, 4, 4, 7),
            (0, 3, 3, 8),
            (0, 0, 4, 11),
            (2, 0, 5, 11),
        ] {
            clip.on_file_contents_request(FileContentsRequest {
                index,
                position,
                requested_size,
                flags: FileContentsFlags::RANGE,
                ..request
            });
            assert_eq!(
                clip.file_progress(),
                Some(Progress::Sending {
                    sent: expected,
                    total: 12
                })
            );
        }
        clip.on_file_contents_request(FileContentsRequest {
            index: 1,
            position: 3,
            requested_size: 1,
            flags: FileContentsFlags::RANGE,
            ..request
        });
        assert_eq!(clip.file_progress(), None);
    }
}
