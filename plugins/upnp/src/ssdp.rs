//! Discovery (SSDP): announces the renderer on every network and answers
//! searches.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use socket2::{Domain, Protocol, Socket, Type};

use crate::http::SERVER;
use crate::net;
use crate::upnp::{DEVICE_TYPE, Service};

const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const PORT: u16 = 1900;
const MAX_AGE: u64 = 1800;
const ANNOUNCE_EVERY: Duration = Duration::from_secs(600);
/// How often to look for new networks (Wi-Fi came up, another address).
const CHECK_EVERY: Duration = Duration::from_secs(15);

pub struct Ssdp {
    pub uuid: String,
    pub http_port: u16,
    pub only: Option<Ipv4Addr>,
}

impl Ssdp {
    fn usn(&self, target: &str) -> String {
        let device = format!("uuid:{}", self.uuid);
        if target == device { device } else { format!("{device}::{target}") }
    }

    fn targets(&self) -> Vec<String> {
        let mut all = vec!["upnp:rootdevice".to_string(), format!("uuid:{}", self.uuid), DEVICE_TYPE.to_string()];
        all.extend(Service::ALL.map(Service::urn));
        all
    }

    /// The targets to answer a search for `st` with.
    fn matching(&self, st: &str) -> Vec<String> {
        let mut all = self.targets();
        if st != "ssdp:all" {
            all.retain(|t| t == st);
        }
        all
    }

    fn location(&self, address: Ipv4Addr) -> String {
        format!("http://{address}:{}/description.xml", self.http_port)
    }

    pub fn run(&self, stop: &Arc<AtomicBool>) -> io::Result<()> {
        let socket = listener()?;
        let mut joined: Vec<Ipv4Addr> = Vec::new();
        let mut announced = Instant::now();
        let mut checked: Option<Instant> = None;
        let mut buf = [0u8; 2048];
        while !stop.load(Ordering::Acquire) {
            if checked.is_none_or(|at| at.elapsed() >= CHECK_EVERY) {
                checked = Some(Instant::now());
                let now = net::addresses(self.only);
                if now != joined {
                    log::info!("announcing on {now:?}, port {}", self.http_port);
                    for gone in joined.iter().filter(|a| !now.contains(a)) {
                        let _ = socket.leave_multicast_v4(&GROUP, gone);
                    }
                    for new in now.iter().filter(|a| !joined.contains(a)) {
                        if let Err(e) = socket.join_multicast_v4(&GROUP, new) {
                            log::warn!("cannot listen for searches on {new}: {e}");
                        }
                    }
                    joined = now;
                    self.announce(&joined, true);
                    announced = Instant::now();
                } else if announced.elapsed() >= ANNOUNCE_EVERY {
                    self.announce(&joined, true);
                    announced = Instant::now();
                }
            }
            match socket.recv_from(&mut buf) {
                Ok((n, SocketAddr::V4(from))) => {
                    if let Some(st) = std::str::from_utf8(&buf[..n]).ok().and_then(search_target) {
                        self.answer(&joined, &st, from);
                    }
                }
                Ok(_) => {}
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
                Err(e) => {
                    // Windows reports a refused earlier answer here.
                    log::debug!("ssdp: {e}");
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
        self.announce(&joined, false);
        Ok(())
    }

    fn answer(&self, addresses: &[Ipv4Addr], st: &str, from: SocketAddrV4) {
        if !net::is_local(*from.ip()) {
            return;
        }
        let matching = self.matching(st);
        if matching.is_empty() {
            return;
        }
        // The address this computer has in the searcher's network.
        let Ok(socket) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) else { return };
        let Some(address) = socket.connect(from).ok().and_then(|()| match socket.local_addr() {
            Ok(SocketAddr::V4(a)) => Some(*a.ip()),
            _ => None,
        }) else {
            return;
        };
        if !addresses.contains(&address) {
            return;
        }
        for target in matching {
            let message = format!(
                "HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age={MAX_AGE}\r\nEXT:\r\nLOCATION: {}\r\nSERVER: {SERVER}\r\n\
                 ST: {target}\r\nUSN: {}\r\nCONTENT-LENGTH: 0\r\n\r\n",
                self.location(address),
                self.usn(&target),
            );
            let _ = socket.send(message.as_bytes());
        }
    }

    fn announce(&self, addresses: &[Ipv4Addr], alive: bool) {
        for address in addresses {
            if let Err(e) = self.announce_on(*address, alive) {
                log::debug!("cannot announce on {address}: {e}");
            }
        }
    }

    fn announce_on(&self, address: Ipv4Addr, alive: bool) -> io::Result<()> {
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        socket.set_multicast_if_v4(&address)?;
        socket.set_multicast_ttl_v4(4)?;
        socket.bind(&SocketAddrV4::new(address, 0).into())?;
        let socket: UdpSocket = socket.into();
        // UDP may lose one: send twice.
        for _ in 0..2 {
            for target in self.targets() {
                let usn = self.usn(&target);
                let message = if alive {
                    format!(
                        "NOTIFY * HTTP/1.1\r\nHOST: {GROUP}:{PORT}\r\nCACHE-CONTROL: max-age={MAX_AGE}\r\n\
                         LOCATION: {}\r\nNT: {target}\r\nNTS: ssdp:alive\r\nSERVER: {SERVER}\r\nUSN: {usn}\r\n\r\n",
                        self.location(address),
                    )
                } else {
                    format!(
                        "NOTIFY * HTTP/1.1\r\nHOST: {GROUP}:{PORT}\r\nNT: {target}\r\nNTS: ssdp:byebye\r\nUSN: {usn}\r\n\r\n"
                    )
                };
                socket.send_to(message.as_bytes(), (GROUP, PORT))?;
            }
        }
        Ok(())
    }
}

/// Port 1900 is shared with every other UPnP program on this computer.
fn listener() -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    #[cfg(unix)]
    socket.set_reuse_port(true)?;
    socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, PORT).into())?;
    socket.set_read_timeout(Some(Duration::from_millis(500)))?;
    Ok(socket.into())
}

/// The `ST` of an `M-SEARCH`.
fn search_target(message: &str) -> Option<String> {
    let mut lines = message.lines();
    if !lines.next()?.starts_with("M-SEARCH ") {
        return None;
    }
    lines
        .filter_map(|l| l.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("ST"))
        .map(|(_, value)| value.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn searches() {
        let s = Ssdp {
            uuid: "u".into(),
            http_port: 1,
            only: None,
        };
        let st = search_target("M-SEARCH * HTTP/1.1\r\nHOST: x:1900\r\nst: ssdp:all\r\n\r\n").unwrap();
        assert_eq!(s.matching(&st).len(), 6);
        assert_eq!(s.matching(DEVICE_TYPE), [DEVICE_TYPE]);
        assert_eq!(s.matching("uuid:u"), ["uuid:u"]);
        assert!(s.matching("urn:schemas-upnp-org:device:MediaServer:1").is_empty());
        assert_eq!(s.usn("uuid:u"), "uuid:u");
        assert_eq!(s.usn("upnp:rootdevice"), "uuid:u::upnp:rootdevice");
        assert_eq!(search_target("NOTIFY * HTTP/1.1\r\nST: x\r\n"), None);
    }
}
