//! Regular files only. All reads operate on the explicit selection, never a
//! path supplied in a FILECONTENTS request. Downloads are published as a batch.
use ironrdp_cliprdr::{
    chunked_fetch::{ChunkedFetch, ChunkedFetchProgress},
    pdu::{
        ClipboardFileAttributes as Attr, FileContentsFlags, FileContentsRequest,
        FileContentsResponse, FileDescriptor,
    },
};
use std::{
    collections::HashSet,
    fs::OpenOptions,
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    sync::atomic::{AtomicU32, Ordering},
};

pub(crate) const MAX_FILES: usize = 32;
const MAX_SIZE: u64 = 64 * 1024 * 1024;
const CHUNK: u32 = 512 * 1024;
const LIMIT: &str = "一次最多复制 32 个普通文件，总计不超过 64 MiB";
const INVALID: &str = "不支持目录、链接、同名文件或无效文件名";
const FAILED: &str = "文件传输失败或大小超过限制，未更新剪贴板";

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct File {
    pub name: String,
    pub bytes: Vec<u8>,
}

fn check_name(name: &str, names: &mut HashSet<String>) -> Result<(), &'static str> {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    if name.is_empty()
        || name.len() > 255
        || name.ends_with(['.', ' '])
        || name
            .chars()
            .any(|c| c.is_control() || r#"\/:*?"<>|"#.contains(c))
        || matches!(stem.as_str(), "CON" | "NUL" | "AUX" | "PRN")
        || matches!(
            stem.as_bytes(),
            [b'C', b'O', b'M', b'1'..=b'9'] | [b'L', b'P', b'T', b'1'..=b'9']
        )
        || !names.insert(name.to_lowercase())
    {
        return Err(INVALID);
    }
    Ok(())
}

pub(super) fn read(paths: Vec<PathBuf>) -> Result<Vec<File>, &'static str> {
    if !(1..=MAX_FILES).contains(&paths.len()) {
        return Err(LIMIT);
    }
    let mut remaining = MAX_SIZE;
    let mut names = HashSet::new();
    let mut files = Vec::new();
    for path in paths {
        let name = path.file_name().and_then(|n| n.to_str()).ok_or(INVALID)?;
        check_name(name, &mut names)?;
        if !path.is_absolute() || !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
            return Err(INVALID);
        }
        let f = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
            .map_err(|_| "无法打开所选文件")?;
        let meta = f.metadata().map_err(|_| INVALID)?;
        if !meta.is_file() {
            return Err(INVALID);
        }
        if meta.len() > remaining {
            return Err(LIMIT);
        }
        let mut bytes = Vec::new();
        f.take(meta.len() + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "无法读取所选文件")?;
        if bytes.len() as u64 != meta.len() {
            return Err("复制期间文件已改变，请重试");
        }
        remaining -= meta.len();
        files.push(File {
            name: name.to_owned(),
            bytes,
        });
    }
    Ok(files)
}

impl File {
    pub fn descriptor(&self) -> FileDescriptor {
        FileDescriptor::new(&self.name)
            .with_attributes(Attr::NORMAL)
            .with_file_size(self.bytes.len() as u64)
    }
    pub fn serve(&self, req: &FileContentsRequest) -> FileContentsResponse<'static> {
        let id = req.stream_id;
        if req.flags == FileContentsFlags::SIZE {
            return FileContentsResponse::new_size_response(id, self.bytes.len() as u64);
        }
        if req.flags == FileContentsFlags::RANGE && req.position <= self.bytes.len() as u64 {
            let tail = &self.bytes[req.position as usize..];
            let len = tail
                .len()
                .min(req.requested_size.min(4 * 1024 * 1024) as usize);
            return FileContentsResponse::new_data_response(id, tail[..len].to_owned());
        }
        FileContentsResponse::new_error(id)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Progress {
    Pending,
    Sending { sent: u64, total: u64 },
    Receiving { received: u64, total: Option<u64> },
}

// Explorer may request the same range twice or read the tail before the
// beginning. Keep a bounded union, so a retry never counts bytes twice.
#[derive(Default)]
pub(super) struct Coverage(Vec<std::ops::Range<u64>>);

impl Coverage {
    pub fn add(&mut self, mut new: std::ops::Range<u64>) {
        if new.is_empty() {
            return;
        }
        let left = self.0.partition_point(|r| r.end < new.start);
        let right = self.0.partition_point(|r| r.start <= new.end);
        if left < right {
            new.start = new.start.min(self.0[left].start);
            new.end = new.end.max(self.0[right - 1].end);
        } else if self.0.len() >= 1024 {
            return;
        }
        self.0.splice(left..right, [new]);
    }
    pub fn bytes(&self) -> u64 {
        self.0.iter().map(|r| r.end - r.start).sum()
    }
}

pub(super) struct Download {
    requested_size: bool,
    received: u64,
    pending: std::collections::VecDeque<FileDescriptor>,
    fetch: Option<ChunkedFetch>,
    done: Vec<File>,
    remaining: u64,
    lock: Option<u32>,
}

impl Download {
    pub fn new(files: &[FileDescriptor], lock: Option<u32>) -> Result<Self, &'static str> {
        if !(1..=MAX_FILES).contains(&files.len()) {
            return Err(LIMIT);
        }
        let mut names = HashSet::new();
        let mut remaining = MAX_SIZE;
        for file in files {
            if file.relative_path.is_some()
                || file
                    .attributes
                    .is_some_and(|a| a.contains(Attr::DIRECTORY) || a.bits() & 0x400 != 0)
            {
                return Err(INVALID);
            }
            check_name(&file.name, &mut names)?;
            remaining = remaining
                .checked_sub(file.file_size.unwrap_or(0))
                .ok_or(LIMIT)?;
        }
        Ok(Self {
            requested_size: false,
            received: 0,
            pending: files.to_vec().into(),
            fetch: None,
            done: Vec::new(),
            remaining: MAX_SIZE,
            lock,
        })
    }

    pub fn progress(&self) -> Progress {
        let total = self
            .pending
            .iter()
            .try_fold(MAX_SIZE - self.remaining, |sum, f| {
                sum.checked_add(f.file_size?)
            });
        Progress::Receiving {
            received: self.received,
            total,
        }
    }

    pub fn next(&mut self) -> Result<Option<FileContentsRequest>, &'static str> {
        static STREAM: AtomicU32 = AtomicU32::new(1);
        while let Some(file) = self.pending.front() {
            if file.file_size == Some(0) {
                self.finish(Vec::new());
                continue;
            }
            let fetch = self.fetch.get_or_insert_with(|| {
                let stream = STREAM.fetch_add(1, Ordering::Relaxed);
                let index = self.done.len() as i32;
                match file.file_size {
                    Some(n) => {
                        ChunkedFetch::new(stream, index, n, CHUNK, self.lock, self.remaining)
                    }
                    None => ChunkedFetch::new_with_size_query(
                        stream,
                        index,
                        CHUNK,
                        self.lock,
                        self.remaining,
                    ),
                }
            });
            let request = fetch.next_request().ok_or(FAILED)?;
            self.requested_size = request.flags == FileContentsFlags::SIZE;
            return Ok(Some(request));
        }
        Ok(None)
    }

    fn finish(&mut self, bytes: Vec<u8>) {
        let file = self.pending.pop_front().unwrap();
        self.remaining -= bytes.len() as u64;
        self.done.push(File {
            name: file.name,
            bytes,
        });
    }

    // Late replies for cancelled transfers must not consume a new request.
    pub fn accept(&mut self, response: &FileContentsResponse<'_>) -> Result<bool, &'static str> {
        let Some(fetch) = self
            .fetch
            .as_mut()
            .filter(|f| f.stream_id() == response.stream_id())
        else {
            return Ok(false);
        };
        let progress = fetch.on_response(response);
        if self.requested_size {
            self.pending.front_mut().unwrap().file_size =
                Some(response.data_as_size().map_err(|_| FAILED)?);
        } else if !response.is_error() {
            self.received += response.data().len() as u64;
        }
        match progress {
            ChunkedFetchProgress::Failed => return Err(FAILED),
            ChunkedFetchProgress::InProgress => (),
            ChunkedFetchProgress::Complete => {
                let bytes = self.fetch.take().unwrap().into_data();
                self.finish(bytes);
            }
        }
        Ok(true)
    }
    pub fn into_files(self) -> Vec<File> {
        self.done
    }
}

pub(crate) struct Staged {
    _directory: tempfile::TempDir,
    pub paths: Vec<PathBuf>,
}
pub(super) fn stage(files: Vec<File>) -> Result<Staged, &'static str> {
    let dir = tempfile::Builder::new()
        .prefix("inm-clipboard-")
        .tempdir()
        .map_err(|_| FAILED)?;
    let mut names = HashSet::new();
    let mut paths = Vec::new();
    for file in files {
        check_name(&file.name, &mut names)?;
        let path = dir.path().join(file.name);
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|_| FAILED)?;
        output.write_all(&file.bytes).map_err(|_| FAILED)?;
        paths.push(path);
    }
    Ok(Staged {
        _directory: dir,
        paths,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn round_trip_multiple_chunks_empty_and_unknown_size() {
        let inputs = vec![
            File {
                name: "a.bin".into(),
                bytes: vec![0x71; CHUNK as usize + 19],
            },
            File {
                name: "空.txt".into(),
                bytes: vec![],
            },
            File {
                name: "hello.txt".into(),
                bytes: b"hello".to_vec(),
            },
        ];
        let mut list: Vec<_> = inputs.iter().map(File::descriptor).collect();
        list[2].file_size = None;
        let mut job = Download::new(&list, None).unwrap();
        let mut requests = Vec::new();
        while let Some(req) = job.next().unwrap() {
            requests.push((req.index, req.position, req.requested_size));
            assert!(
                !job.accept(&FileContentsResponse::new_error(
                    req.stream_id.wrapping_add(1)
                ))
                .unwrap()
            );
            assert!(job.accept(&inputs[req.index as usize].serve(&req)).unwrap());
        }
        assert_eq!(
            requests,
            vec![
                (0, 0, CHUNK),
                (0, u64::from(CHUNK), 19),
                (2, 0, 8),
                (2, 0, 5)
            ]
        );
        let output = job.into_files();
        assert_eq!(output, inputs);
        let batch = stage(output).unwrap();
        let path = batch.paths[0].clone();
        assert_eq!(read(batch.paths.clone()).unwrap(), inputs);
        drop(batch);
        assert!(!path.exists());
    }

    #[test]
    fn rejects_invalid_names_directories_duplicates_links_and_oversize() {
        for name in [
            "..", ".", "a/b", r"a\b", "c:foo", "NUL.txt", "bad.", "x\0y", "~?", "com1",
        ] {
            assert!(Download::new(&[FileDescriptor::new(name)], None).is_err());
        }
        let file = FileDescriptor::new("a");
        assert!(Download::new(&[file.clone(), FileDescriptor::new("A")], None).is_err());
        assert!(Download::new(&[file.clone().with_attributes(Attr::DIRECTORY)], None).is_err());
        assert!(
            Download::new(
                &[file.clone().with_relative_path("folder".to_owned())],
                None
            )
            .is_err()
        );
        assert!(Download::new(&[file.clone().with_file_size(MAX_SIZE + 1)], None).is_err());
        assert!(Download::new(&vec![file.clone(); MAX_FILES + 1], None).is_err());
        let mut job = Download::new(&[file], None).unwrap();
        let req = job.next().unwrap().unwrap();
        assert!(
            job.accept(&FileContentsResponse::new_size_response(
                req.stream_id,
                MAX_SIZE + 1
            ))
            .is_err()
        );
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("link");
        let path = dir.path().join("file");
        std::fs::write(&path, b"sample").unwrap();
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(read(vec![link]).is_err());
        assert!(read(vec![dir.path().to_owned()]).is_err());
    }

    #[test]
    fn failed_chunk_and_untrusted_range_never_return_partial_files() {
        let mut job =
            Download::new(&[FileDescriptor::new("file").with_file_size(3)], None).unwrap();
        let mut req = job.next().unwrap().unwrap();
        assert!(
            job.accept(&FileContentsResponse::new_data_response(
                req.stream_id,
                vec![1, 2, 3, 4]
            ))
            .is_err()
        );
        let file = File {
            name: "x".into(),
            bytes: vec![1, 2, 3],
        };
        req.position = u64::MAX;
        assert!(file.serve(&req).is_error());
        req.position = 2;
        req.requested_size = u32::MAX;
        assert_eq!(file.serve(&req).data(), &[3]);
    }
}

#[test]
fn clipboard_progress_accounts_for_unknown_file_sizes_and_late_chunks() {
    let mut job = Download::new(
        &[
            FileDescriptor::new("first").with_file_size(1),
            FileDescriptor::new("second"),
        ],
        None,
    )
    .unwrap();
    let first = job.next().unwrap().unwrap();
    job.accept(&FileContentsResponse::new_data_response(
        first.stream_id,
        vec![1],
    ))
    .unwrap();
    let size = job.next().unwrap().unwrap();
    assert_eq!(
        job.progress(),
        Progress::Receiving {
            received: 1,
            total: None
        }
    );
    assert!(
        !job.accept(&FileContentsResponse::new_error(first.stream_id))
            .unwrap()
    );
    job.accept(&FileContentsResponse::new_size_response(size.stream_id, 5))
        .unwrap();
    assert_eq!(
        job.progress(),
        Progress::Receiving {
            received: 1,
            total: Some(6)
        }
    );
    let rest = job.next().unwrap().unwrap();
    job.accept(&FileContentsResponse::new_data_response(
        rest.stream_id,
        vec![1, 2, 3],
    ))
    .unwrap();
    assert_eq!(
        job.progress(),
        Progress::Receiving {
            received: 4,
            total: Some(6)
        }
    );
}
