//! RFB version negotiation, authentication and client preferences.
use super::{
    desktop::{COPY_RECT, DESKTOP_SIZE, Desktop, EXTENDED_DESKTOP_SIZE, RAW},
    skip_text,
};
use des::{
    Des,
    cipher::{BlockCipherEncrypt, KeyInit},
};
use std::io::{Error, Result};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use zeroize::Zeroizing;

const NONE: u8 = 1;
const VNC_AUTH: u8 = 2;
const APPLE_REMOTE_DESKTOP: u8 = 30;
const APPLE_BANNER: &[u8; 12] = b"RFB 003.889\n";
const RFB_38: &[u8; 12] = b"RFB 003.008\n";

pub(super) async fn connect(
    address: String,
    password: Zeroizing<String>,
) -> Result<(TcpStream, Desktop)> {
    use crate::profiles::Target;
    let targets = Target::list(&address, 5900).map_err(Error::other)?;
    let (_, mut socket) = Target::dial(targets).await?;
    socket.set_nodelay(true)?;
    let apple = authenticate(&mut socket, password).await?;
    socket.write_u8(1).await?; // shared desktop
    let desktop =
        Desktop::new(socket.read_u16().await?, socket.read_u16().await?)?.with_apple_layout(apple);
    socket.read_exact(&mut [0; 16]).await?; // replace the server's pixel format below
    skip_text(&mut socket).await?;

    // SetPixelFormat: 32-bit little-endian BGRX.
    socket
        .write_all(&[
            0, 0, 0, 0, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0,
        ])
        .await?;
    let mut encodings = vec![2, 0, 0, 4];
    for encoding in [RAW, COPY_RECT, DESKTOP_SIZE, EXTENDED_DESKTOP_SIZE] {
        encodings.extend_from_slice(&encoding.to_be_bytes());
    }
    socket.write_all(&encodings).await?;
    socket.write_all(&desktop.request(false)).await?;
    Ok((socket, desktop))
}

async fn authenticate(socket: &mut TcpStream, password: Zeroizing<String>) -> Result<bool> {
    let mut banner = [0; 12];
    socket.read_exact(&mut banner).await?;
    // Apple Screen Sharing advertises 3.889. Reply with the standard
    // version we implement, never echo Apple's extension banner.
    let negotiated = match &banner {
        b"RFB 003.003\n" | b"RFB 003.007\n" | RFB_38 => &banner,
        APPLE_BANNER => RFB_38,
        _ => return Err(Error::other("不支持的 RFB 版本，仅支持 3.3、3.7 和 3.8")),
    };
    socket.write_all(negotiated).await?;
    let server_selects = negotiated == b"RFB 003.003\n";
    let offered = if server_selects {
        let method = socket.read_u32().await?;
        vec![u8::try_from(method).map_err(|_| Error::other("不支持的 VNC 认证方式"))?]
    } else {
        let count = socket.read_u8().await?;
        let mut types = vec![0; usize::from(count)];
        socket.read_exact(&mut types).await?;
        types
    };

    // A supplied password is never silently downgraded to None.
    let auth = if password.is_empty() { NONE } else { VNC_AUTH };
    let mac = &banner == APPLE_BANNER || offered.contains(&APPLE_REMOTE_DESKTOP);
    if !offered.contains(&auth) {
        return Err(Error::other(if offered.is_empty() || offered == [0] {
            "服务器拒绝连接"
        } else if mac && !offered.contains(&VNC_AUTH) {
            "Mac 未提供 VNC 密码认证。请在被控 Mac 的「屏幕共享」设置中启用「VNC 显示程序可以使用密码控制屏幕」。暂不支持 macOS 账户登录。"
        } else if mac {
            "请输入被控 Mac 在「屏幕共享」中设置的 VNC 专用密码"
        } else if offered.contains(&VNC_AUTH) {
            "服务器需要 VNC 密码"
        } else if offered.contains(&NONE) {
            "服务器未提供密码认证，确认允许免认证后请清空密码"
        } else {
            "不支持服务器要求的认证方式，仅支持传统 VNC 密码或免认证"
        }));
    }
    if !server_selects {
        socket.write_u8(auth).await?;
    }
    if auth == VNC_AUTH {
        let mut challenge = [0; 16];
        socket.read_exact(&mut challenge).await?;
        respond(&password, &mut challenge)?;
        socket.write_all(&challenge).await?;
    }
    drop(password);
    if (auth == VNC_AUTH || negotiated == RFB_38) && socket.read_u32().await? != 0 {
        return Err(Error::other("认证失败，请核对 VNC 密码和服务器设置"));
    }
    Ok(mac)
}

fn respond(password: &str, challenge: &mut [u8; 16]) -> Result<()> {
    if password.len() > 8 {
        return Err(Error::other("传统 VNC 密码最多 8 字节"));
    }
    let mut key = Zeroizing::new([0u8; 8]);
    for (byte, input) in key.iter_mut().zip(password.bytes()) {
        *byte = input.reverse_bits();
    }
    let cipher = Des::new((&*key).into());
    for block in challenge.as_chunks_mut::<8>().0 {
        cipher.encrypt_block(block.into());
    }
    Ok(())
}
