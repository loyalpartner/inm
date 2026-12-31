//! mDNS finds candidates, never authorizes them. A single TLS 1.3 connection
//! has a fresh certificate and a short code bound to that handshake. Both
//! screens must confirm it before the sender releases any connection data.
mod discovery;

use super::{MAX_BYTES, Share};
use discovery::{accept, browse, interfaces, nearby};
use rustls::{
    ClientConfig, RootCertStore, ServerConfig,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName},
};
use std::{
    net::{SocketAddr, SocketAddrV4},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::{mpsc, oneshot},
    time::timeout,
};
use tokio_rustls::{TlsAcceptor, TlsConnector};

const HOST: &str = "inm.local";
const LABEL: &[u8] = b"EXPORTER-inm-sync-v1";
const TTL: Duration = Duration::from_secs(120);
const HANDSHAKE: Duration = Duration::from_secs(7);

pub(crate) enum Mode {
    Share(Share),
    Browse,
    Receive(SocketAddrV4),
}

pub(crate) enum Event {
    Sharing(String),
    Found(Vec<(String, SocketAddrV4)>),
    Pair {
        code: String,
        peer: SocketAddr,
        sending: bool,
        confirm: Option<oneshot::Sender<()>>,
    },
    Received(Share),
    Sent,
    Failed(String),
}

type Tx = mpsc::Sender<Event>;

pub(crate) struct Job(tokio::task::JoinHandle<()>);
impl Drop for Job {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Job {
    pub fn start(mode: Mode) -> (Self, mpsc::Receiver<Event>) {
        let (tx, rx) = mpsc::channel(2);
        let task = crate::session::runtime().spawn(async move {
            let result = timeout(TTL, run(mode, &tx))
                .await
                .unwrap_or_else(|_| Err("同步已超时，请重新开始".into()));
            if let Err(err) = result {
                let _ = tx.send(Event::Failed(err)).await;
            }
        });
        (Self(task), rx)
    }
}

fn err(e: impl std::fmt::Display) -> String {
    format!("局域网同步失败 · {e}")
}
async fn send(tx: &Tx, e: Event) -> Result<(), String> {
    tx.send(e).await.map_err(|_| "同步已取消".into())
}

async fn run(mode: Mode, tx: &Tx) -> Result<(), String> {
    let lan = interfaces()?;
    match mode {
        Mode::Browse => browse(&lan, tx).await,
        Mode::Share(share) => {
            share.check()?;
            let data = serde_json::to_vec(&share).map_err(err)?;
            if data.len() > MAX_BYTES {
                return Err("分享内容超过 1 MiB".into());
            }
            let socket = accept(&lan, tx).await?;
            deliver(socket, &data, tx).await
        }
        Mode::Receive(peer) => {
            if !nearby(&lan, *peer.ip()) || peer.port() < 1024 {
                return Err("设备已离开当前局域网".into());
            }
            let stream = timeout(HANDSHAKE, TcpStream::connect(peer))
                .await
                .map_err(|_| "连接设备超时")?
                .map_err(err)?;
            receive(stream, tx).await
        }
    }
}

async fn confirm(tx: &Tx, peer: SocketAddr, key: [u8; 4], sending: bool) -> Result<(), String> {
    let (confirm, wait) = oneshot::channel();
    let code = format!("{:02X}{:02X}  {:02X}{:02X}", key[0], key[1], key[2], key[3]);
    send(
        tx,
        Event::Pair {
            code,
            peer,
            sending,
            confirm: Some(confirm),
        },
    )
    .await?;
    wait.await.map_err(|_| "已取消核对".into())
}

// The public certificate is sent before TLS, like the untrusted service
// record. Verify proof of possession using rustls and authenticate the
// resulting session out of band. No exception to TLS verification is stored.
async fn deliver(mut stream: TcpStream, data: &[u8], tx: &Tx) -> Result<(), String> {
    let peer = stream.peer_addr().map_err(err)?;
    let mut tls = timeout(HANDSHAKE, async {
        let identity = rcgen::generate_simple_self_signed(vec![HOST.into()]).map_err(err)?;
        let cert = identity.cert.der().clone();
        let key = PrivatePkcs8KeyDer::from(identity.signing_key.serialize_der());
        let config = ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(err)?
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], key.into())
        .map_err(err)?;
        stream.write_u16(cert.len() as u16).await.map_err(err)?;
        stream.write_all(&cert).await.map_err(err)?;
        TlsAcceptor::from(Arc::new(config))
            .accept(stream)
            .await
            .map_err(err)
    })
    .await
    .map_err(|_| "设备握手超时")??;
    let key = tls
        .get_ref()
        .1
        .export_keying_material([0; 4], LABEL, None)
        .map_err(err)?;
    let accepted = async {
        match tls.read_u8().await {
            Ok(1) => Ok(()),
            _ => Err("接收端已取消".to_owned()),
        }
    };
    tokio::try_join!(confirm(tx, peer, key, true), accepted)?;
    tls.write_u32(data.len() as u32).await.map_err(err)?;
    tls.write_all(data).await.map_err(err)?;
    tls.flush().await.map_err(err)?;
    if tls.read_u8().await.map_err(err)? != 2 {
        return Err("接收端未确认".into());
    }
    send(tx, Event::Sent).await
}

async fn receive(mut stream: TcpStream, tx: &Tx) -> Result<(), String> {
    let peer = stream.peer_addr().map_err(err)?;
    let mut tls = timeout(HANDSHAKE, async {
        let len = stream.read_u16().await.map_err(err)?;
        if !(1..=4096).contains(&len) {
            return Err("配对证书大小无效".to_owned());
        }
        let mut buf = vec![0; len as usize];
        stream.read_exact(&mut buf).await.map_err(err)?;
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(buf)).map_err(err)?;
        let config = ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(err)?
        .with_root_certificates(roots)
        .with_no_client_auth();
        TlsConnector::from(Arc::new(config))
            .connect(ServerName::try_from(HOST).map_err(err)?, stream)
            .await
            .map_err(err)
    })
    .await
    .map_err(|_| "设备握手超时")??;
    let key = tls
        .get_ref()
        .1
        .export_keying_material([0; 4], LABEL, None)
        .map_err(err)?;
    tokio::select! {
        result = confirm(tx, peer, key, false) => result?,
        _ = tls.read_u8() => return Err("对方已停止分享，或提前发送了数据".into()),
    }
    tls.write_u8(1).await.map_err(err)?;
    tls.flush().await.map_err(err)?;
    let len = tls.read_u32().await.map_err(err)? as usize;
    if len == 0 || len > MAX_BYTES {
        return Err("远端数据大小无效".into());
    }
    let mut buf = vec![0; len];
    tls.read_exact(&mut buf).await.map_err(err)?;
    let data: Share = serde_json::from_slice(&buf).map_err(|_| "设备的同步格式无效")?;
    data.check()?;
    tls.write_u8(2).await.map_err(err)?;
    tls.flush().await.map_err(err)?;
    send(tx, Event::Received(data)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn sender_and_receiver_must_both_approve_the_same_session() {
        timeout(Duration::from_secs(5), async {
            for approve in [false, true] {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let client = TcpStream::connect(listener.local_addr().unwrap())
                    .await
                    .unwrap();
                let (server, _) = listener.accept().await.unwrap();
                let data = serde_json::to_vec(&Share::local(
                    &[],
                    &[crate::vnc::Profile::new(None, "pc", "desk", "group").unwrap()],
                    &[],
                ))
                .unwrap();
                let (tx, mut server_events) = mpsc::channel(2);
                let (rx, mut client_events) = mpsc::channel(2);
                let a = tokio::spawn(async move { deliver(server, &data, &tx).await });
                let b = tokio::spawn(async move { receive(client, &rx).await });
                let Some(Event::Pair {
                    code: s,
                    confirm: Some(allow),
                    sending: true,
                    ..
                }) = server_events.recv().await
                else {
                    panic!("server did not pair: {:?}", a.await)
                };
                let Some(Event::Pair {
                    code: c,
                    confirm: Some(accept),
                    sending: false,
                    ..
                }) = client_events.recv().await
                else {
                    panic!("client did not pair: {:?}", b.await)
                };
                assert_eq!(s, c);
                accept.send(()).unwrap();
                assert!(
                    timeout(Duration::from_millis(35), client_events.recv())
                        .await
                        .is_err()
                );
                if approve {
                    allow.send(()).unwrap();
                    a.await.unwrap().unwrap();
                    b.await.unwrap().unwrap();
                    assert!(matches!(server_events.recv().await, Some(Event::Sent)));
                    let Some(Event::Received(share)) = client_events.recv().await else {
                        panic!()
                    };
                    assert_eq!(share.vnc[0].name, "desk");
                } else {
                    drop(allow);
                    assert!(a.await.unwrap().is_err());
                    assert!(b.await.unwrap().is_err());
                    assert!(client_events.recv().await.is_none());
                }
            }
        })
        .await
        .unwrap()
    }
}
