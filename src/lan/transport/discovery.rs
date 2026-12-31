//! Only advertise the random service name and port, on private IPv4 links.
use super::{Event, Tx, err, send};
use if_addrs::{IfAddr, Ifv4Addr};
use mdns_sd::{IfKind, ServiceDaemon, ServiceEvent, ServiceInfo};
use std::{
    collections::BTreeMap,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

const SERVICE: &str = "_inm-sync._tcp.local.";
fn private(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_link_local()
}

pub(super) fn nearby(lan: &[Ifv4Addr], ip: Ipv4Addr) -> bool {
    private(ip)
        && !lan.iter().any(|i| i.ip == ip)
        && lan.iter().any(|i| {
            let mask = u32::from(i.netmask);
            let network = u32::from(i.ip) & mask;
            let peer = u32::from(ip);
            mask != 0 && peer & mask == network && peer != network && peer != (network | !mask)
        })
}

struct Discovery {
    daemon: ServiceDaemon,
    advertised: Option<String>,
}

impl Drop for Discovery {
    fn drop(&mut self) {
        if let Some(name) = self.advertised.take() {
            let _ = self.daemon.unregister(&name);
        }
        let _ = self.daemon.shutdown();
    }
}

impl Discovery {
    fn advertise(&mut self, port: u16) -> Result<String, String> {
        let name = format!("inm-{}", &Uuid::new_v4().simple().to_string()[..8]);
        let info = ServiceInfo::new(SERVICE, &name, &format!("{name}.local."), (), port, None)
            .map_err(err)?
            .enable_addr_auto();
        self.advertised = Some(info.get_fullname().to_owned());
        self.daemon.register(info).map_err(err)?;
        Ok(name)
    }
    fn start(lan: &[Ifv4Addr]) -> Result<Self, String> {
        let dns = Self {
            daemon: ServiceDaemon::new().map_err(err)?,
            advertised: None,
        };
        dns.daemon.disable_interface(IfKind::All).map_err(err)?;
        for nic in lan {
            dns.daemon
                .enable_interface(IfKind::Addr(nic.ip.into()))
                .map_err(err)?;
        }
        Ok(dns)
    }
}

pub(super) fn interfaces() -> Result<Vec<Ifv4Addr>, String> {
    let lan: Vec<_> = if_addrs::get_if_addrs()
        .map_err(err)?
        .into_iter()
        .filter_map(|i| match i.addr {
            IfAddr::V4(v) if private(v.ip) && v.prefixlen > 0 && v.prefixlen < 31 => Some(v),
            _ => None,
        })
        .collect();
    if lan.is_empty() {
        return Err("未找到局域网 IPv4 接口，请检查网络".into());
    }
    Ok(lan)
}

pub(super) async fn browse(lan: &[Ifv4Addr], tx: &Tx) -> Result<(), String> {
    let dns = Discovery::start(lan)?;
    let receiver = dns.daemon.browse(SERVICE).map_err(err)?;
    let mut devices = BTreeMap::new();
    loop {
        match receiver.recv_async().await.map_err(err)? {
            ServiceEvent::ServiceResolved(info) => {
                let key = info.get_fullname().to_owned();
                let Some(id) = key
                    .strip_prefix("inm-")
                    .and_then(|s| s.split_once('.'))
                    .map(|(id, _)| id)
                else {
                    continue;
                };
                if id.len() != 8
                    || !id.bytes().all(|c| c.is_ascii_hexdigit())
                    || info.get_port() < 1024
                    || (devices.len() >= 32 && !devices.contains_key(&key))
                {
                    continue;
                }
                let Some(ip) = info
                    .get_addresses_v4()
                    .into_iter()
                    .filter(|ip| nearby(lan, *ip))
                    .min()
                else {
                    continue;
                };
                let row = (format!("inm-{id}"), SocketAddrV4::new(ip, info.get_port()));
                if devices.get(&key) == Some(&row) {
                    continue;
                }
                devices.insert(key, row);
            }
            ServiceEvent::ServiceRemoved(_, key) => {
                if devices.remove(&key).is_none() {
                    continue;
                }
            }
            _ => continue,
        }
        send(tx, Event::Found(devices.values().cloned().collect())).await?;
    }
}
pub(super) async fn accept(lan: &[Ifv4Addr], tx: &Tx) -> Result<TcpStream, String> {
    let socket = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0))
        .await
        .map_err(err)?;
    let mut dns = Discovery::start(lan)?;
    let name = dns.advertise(socket.local_addr().map_err(err)?.port())?;
    send(tx, Event::Sharing(name)).await?;
    loop {
        let (stream, addr) = socket.accept().await.map_err(err)?;
        if let SocketAddr::V4(peer) = addr
            && nearby(lan, *peer.ip())
        {
            return Ok(stream);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    #[ignore = "requires multicast on the loopback interface"]
    async fn loopback_mdns_advertises_only_the_temporary_service() {
        let lan = [Ifv4Addr {
            ip: Ipv4Addr::LOCALHOST,
            netmask: Ipv4Addr::new(255, 0, 0, 0),
            prefixlen: 8,
            broadcast: None,
        }];
        let mut host = Discovery::start(&lan).unwrap();
        let guest = Discovery::start(&lan).unwrap();
        let rx = guest.daemon.browse(SERVICE).unwrap();
        let name = host.advertise(12345).unwrap();
        let found = tokio::time::timeout(std::time::Duration::from_secs(7), async {
            loop {
                if let ServiceEvent::ServiceResolved(info) = rx.recv_async().await.unwrap()
                    && info.get_fullname().starts_with(&name)
                {
                    break info;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(found.get_port(), 12345);
        assert_eq!(
            found.get_addresses_v4(),
            std::collections::HashSet::from([Ipv4Addr::LOCALHOST])
        );
    }

    #[test]
    fn discovery_rejects_self_broadcast_and_foreign_networks() {
        let nic = Ifv4Addr {
            ip: Ipv4Addr::new(192, 168, 1, 2),
            netmask: Ipv4Addr::new(255, 255, 255, 0),
            prefixlen: 24,
            broadcast: None,
        };
        let lan = &[nic];
        assert!(nearby(lan, Ipv4Addr::new(192, 168, 1, 3)));
        for ip in [
            "192.168.1.2",
            "192.168.2.3",
            "192.168.1.255",
            "192.168.1.0",
            "127.0.0.1",
            "224.0.0.1",
            "203.0.113.1",
        ] {
            assert!(!nearby(lan, ip.parse().unwrap()), "{ip}");
        }
    }
}
