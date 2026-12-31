//! Embedded RFB client (RFC 6143). Only request encodings we can decode.
//! Each connection owns a framebuffer, a TCP stream and its own input queue.
mod desktop;
mod handshake;
mod input;
mod layout;

use crate::session::{self, ConsoleHandle, FrameBudget, InputEvent};
use desktop::{Desktop, Update};
use futures::channel::mpsc;
use session::ConsoleFrame;
use std::{
    io::{self, Error, Result},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    sync::mpsc::{Receiver, Sender, UnboundedReceiver},
    time::{Instant, sleep_until, timeout},
};
use zeroize::Zeroizing;

type Frames = mpsc::UnboundedSender<ConsoleFrame>;
const TIMEOUT: Duration = Duration::from_secs(20);

pub fn connect(
    address: String,
    password: Zeroizing<String>,
) -> (ConsoleHandle, mpsc::UnboundedReceiver<ConsoleFrame>) {
    let (handle, input) = ConsoleHandle::channel();
    let (tx, rx) = mpsc::unbounded();
    let budget = handle.budget.clone();
    let failure = handle.failure.clone();
    let peer = handle.peer.clone();
    session::runtime().spawn(async move {
        if let Err(e) = run(address, password, input, budget, &tx, &peer).await {
            *failure.lock().unwrap() = Some(format!("VNC · {e}"));
        }
        // watch_frames reads the failure when the last sender drops.
        drop(tx);
    });
    (handle, rx)
}

async fn run(
    address: String,
    password: Zeroizing<String>,
    mut events: UnboundedReceiver<InputEvent>,
    budget: FrameBudget,
    frames: &Frames,
    peer: &std::sync::OnceLock<std::net::SocketAddr>,
) -> Result<()> {
    let start = timeout(TIMEOUT, handshake::connect(address, password));
    tokio::pin!(start);
    let (socket, desktop) = loop {
        tokio::select! {
            result = &mut start => break result.map_err(|_| Error::other("连接或认证超时"))??,
            event = events.recv() => {
                if matches!(event, None | Some(InputEvent::Shutdown)) {
                    return Ok(());
                }
            }
        }
    };
    if let Ok(addr) = socket.peer_addr() {
        let _ = peer.set(addr);
    }
    let (read, write) = socket.into_split();
    // One writer preserves message boundaries. Keeping both futures in this
    // task lets shutdown cancel a partial frame without restarting its read.
    let (requests, pending) = tokio::sync::mpsc::channel(1);
    tokio::select! {
        result = read_frames(BufReader::new(read), desktop, budget, frames, requests) => result,
        result = write_messages(write, events, pending) => result,
    }
}

async fn write_messages(
    mut writer: impl AsyncWrite + Unpin,
    mut events: UnboundedReceiver<InputEvent>,
    mut requests: Receiver<[u8; 10]>,
) -> Result<()> {
    let mut input = input::Input::default();
    loop {
        let bytes = tokio::select! {
            Some(request) = requests.recv() => smallvec::SmallVec::from_slice(&request),
            event = events.recv() => match event {
                None | Some(InputEvent::Shutdown) => return Ok(()),
                Some(event) => input.encode(event),
            }
        };
        timeout(TIMEOUT, writer.write_all(&bytes))
            .await
            .map_err(|_| Error::other("发送 VNC 消息超时"))??;
    }
}

async fn read_frames(
    mut reader: impl AsyncRead + Unpin,
    mut desktop: Desktop,
    budget: FrameBudget,
    frames: &Frames,
    requests: Sender<[u8; 10]>,
) -> Result<()> {
    let mut next_frame = Instant::now();
    let mut frame_deadline = next_frame + TIMEOUT;
    let mut received = false;
    let mut dirty = false;
    loop {
        // Only race the cancellation-safe message tag against publication.
        // A hidden tab still consumes deltas. Becoming visible publishes
        // the latest complete frame even if the desktop stopped changing.
        let kind = tokio::select! {
            biased;
            _ = async {
                if next_frame > Instant::now() {
                    sleep_until(next_frame).await;
                }
                budget.ready().await;
            }, if dirty => {
                budget.took_frame();
                let frame = ConsoleFrame { screens: desktop.screens(), image: Arc::new(desktop.snapshot()) };
                if frames.unbounded_send(frame).is_err() {
                    return Ok(());
                }
                dirty = false;
                next_frame = Instant::now() + session::frame_interval();
                continue;
            }
            _ = sleep_until(frame_deadline), if !received => {
                return Err(Error::other("等待画面超时"));
            }
            kind = reader.read_u8() => kind?,
        };
        let deadline = if received {
            Instant::now() + TIMEOUT
        } else {
            frame_deadline
        };
        let change = tokio::time::timeout_at(deadline, desktop.message(kind, &mut reader))
            .await
            .map_err(|_| Error::other("接收画面超时"))??;
        match change {
            Update::Other => continue,
            Update::Layout => {
                // A layout notification does not satisfy the outstanding
                // pixel request. Repaint an existing frame without polling.
                dirty |= received;
                continue;
            }
            Update::Pixels => {
                dirty = true;
                received = true;
            }
            Update::Resize | Update::ExtendedResize => {
                if received {
                    frame_deadline = Instant::now() + TIMEOUT;
                }
                dirty = false;
                received = false;
            }
            Update::Empty => {}
        }
        // A full request forces another ExtendedDesktopSize notification.
        let incremental = received || change == Update::ExtendedResize;
        if requests.send(desktop.request(incremental)).await.is_err() {
            return Ok(());
        }
    }
}

async fn skip_text(reader: &mut (impl AsyncRead + Unpin)) -> Result<()> {
    let size = reader.read_u32().await?;
    if size > 1024 * 1024 {
        return Err(Error::other("服务器文本过长"));
    }
    if tokio::io::copy(&mut reader.take(size.into()), &mut tokio::io::sink()).await?
        != u64::from(size)
    {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests;
