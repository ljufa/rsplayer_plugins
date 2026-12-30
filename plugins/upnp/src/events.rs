//! Event subscriptions (GENA): tells subscribed control apps what changed.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::net::is_local;
use crate::state::Shared;
use crate::upnp::{Service, evented, property_set};

/// Changes that come together go out in one message.
const COALESCE: Duration = Duration::from_millis(100);
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_FAILURES: u32 = 3;
const MAX_SUBSCRIPTIONS: usize = 64;
const DEFAULT_SECS: u64 = 1800;

struct Subscription {
    sid: String,
    service: Service,
    callback: Callback,
    expires: Instant,
    seq: u32,
    /// What the subscriber knows. Empty: it gets everything.
    known: Vec<(&'static str, String)>,
    failures: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Callback {
    address: SocketAddrV4,
    path: String,
}

impl Callback {
    /// The first usable URL of a `CALLBACK: <http://1.2.3.4:5/x><...>`
    /// header. Only literal addresses in the local network: a subscription
    /// must not make us send requests to the outside.
    fn parse(header: &str) -> Option<Self> {
        header.split('<').skip(1).find_map(|part| {
            let url = part.split('>').next()?;
            let rest = url.strip_prefix("http://")?;
            let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
            let (ip, port) = match authority.split_once(':') {
                Some((ip, port)) => (ip, port.parse().ok()?),
                None => (authority, 80),
            };
            let ip: Ipv4Addr = ip.parse().ok()?;
            let clean = !path.contains(|c: char| c.is_whitespace() || c.is_control());
            (is_local(ip) && clean).then(|| Self {
                address: SocketAddrV4::new(ip, port),
                path: format!("/{path}"),
            })
        })
    }
}

pub struct Subscriptions {
    list: Mutex<Vec<Subscription>>,
    changed: Sender<()>,
}

/// What to answer a SUBSCRIBE: the SID and the timeout in seconds.
pub struct Granted {
    pub sid: String,
    pub seconds: u64,
}

impl Subscriptions {
    pub const fn new(changed: Sender<()>) -> Self {
        Self {
            list: Mutex::new(Vec::new()),
            changed,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Subscription>> {
        self.list.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `Err` is the HTTP status.
    pub fn subscribe(&self, service: Service, callback: &str, timeout: Option<&str>) -> Result<Granted, u16> {
        let callback = Callback::parse(callback).ok_or(412u16)?;
        let seconds = seconds(timeout);
        let sid = format!("uuid:{}", uuid::Uuid::new_v4());
        let mut list = self.lock();
        let now = Instant::now();
        list.retain(|s| s.expires > now);
        if list.len() >= MAX_SUBSCRIPTIONS {
            return Err(503);
        }
        list.push(Subscription {
            sid: sid.clone(),
            service,
            callback,
            expires: now + Duration::from_secs(seconds),
            seq: 0,
            known: Vec::new(),
            failures: 0,
        });
        drop(list);
        // The first event, after the answer to this request.
        let _ = self.changed.send(());
        Ok(Granted { sid, seconds })
    }

    pub fn renew(&self, sid: &str, timeout: Option<&str>) -> Result<Granted, u16> {
        let seconds = seconds(timeout);
        let now = Instant::now();
        let mut list = self.lock();
        let subscription = list.iter_mut().find(|s| s.sid == sid && s.expires > now).ok_or(412u16)?;
        subscription.expires = now + Duration::from_secs(seconds);
        Ok(Granted {
            sid: sid.to_string(),
            seconds,
        })
    }

    pub fn unsubscribe(&self, sid: &str) -> Result<(), u16> {
        let mut list = self.lock();
        let before = list.len();
        list.retain(|s| s.sid != sid);
        if list.len() < before { Ok(()) } else { Err(412) }
    }

    /// Sends events until the plugin ends.
    pub fn run(self: Arc<Self>, shared: &Shared, changed: &Receiver<()>) {
        loop {
            match changed.recv_timeout(Duration::from_secs(60)) {
                Ok(()) => {
                    std::thread::sleep(COALESCE);
                    while changed.try_recv().is_ok() {}
                    self.deliver(shared);
                }
                Err(RecvTimeoutError::Timeout) => self.lock().retain(|s| s.expires > Instant::now()),
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn deliver(&self, shared: &Shared) {
        let state = shared.snapshot();
        let mut messages = Vec::new();
        for s in self.lock().iter_mut() {
            let values = evented(s.service, &state);
            let news: Vec<_> = values.iter().filter(|v| !s.known.contains(v)).cloned().collect();
            if news.is_empty() {
                continue;
            }
            s.known = values;
            messages.push((s.sid.clone(), s.callback.clone(), s.seq, property_set(s.service, &news)));
            // Wraps to 1: 0 marks the first event.
            s.seq = s.seq.checked_add(1).unwrap_or(1);
        }
        // Not under the lock: a dead subscriber takes until the timeout.
        for (sid, callback, seq, body) in messages {
            let result = notify(&callback, &sid, seq, &body);
            let mut list = self.lock();
            if let Some(i) = list.iter().position(|s| s.sid == sid) {
                match result {
                    Ok(()) => list[i].failures = 0,
                    Err(e) => {
                        log::debug!("event to {} failed: {e}", callback.address);
                        list[i].failures += 1;
                        if list[i].failures >= MAX_FAILURES {
                            list.remove(i);
                        }
                    }
                }
            }
        }
    }
}

fn seconds(timeout: Option<&str>) -> u64 {
    timeout
        .and_then(|t| t.trim().to_ascii_lowercase().strip_prefix("second-")?.parse().ok())
        .unwrap_or(DEFAULT_SECS)
        .clamp(60, DEFAULT_SECS)
}

fn notify(callback: &Callback, sid: &str, seq: u32, body: &str) -> std::io::Result<()> {
    let mut stream = TcpStream::connect_timeout(&callback.address.into(), DELIVERY_TIMEOUT)?;
    stream.set_read_timeout(Some(DELIVERY_TIMEOUT))?;
    stream.set_write_timeout(Some(DELIVERY_TIMEOUT))?;
    let request = format!(
        "NOTIFY {} HTTP/1.1\r\nHOST: {}\r\nCONTENT-TYPE: text/xml; charset=\"utf-8\"\r\nCONTENT-LENGTH: {}\r\n\
         NT: upnp:event\r\nNTS: upnp:propchange\r\nSID: {sid}\r\nSEQ: {seq}\r\nCONNECTION: close\r\n\r\n{body}",
        callback.path,
        callback.address,
        body.len(),
    );
    stream.write_all(request.as_bytes())?;
    // Wait for the answer: closing earlier resets the connection on some.
    let mut answer = [0u8; 256];
    let _ = stream.read(&mut answer)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callbacks() {
        let c = Callback::parse("<http://192.168.1.5:4004/evt/1?a=b>").unwrap();
        assert_eq!(c.address, "192.168.1.5:4004".parse().unwrap());
        assert_eq!(c.path, "/evt/1?a=b");
        assert_eq!(Callback::parse("<http://[fe80::1]:1/><http://10.0.0.1>").unwrap().path, "/");
        for bad in ["", "http://192.168.1.5/", "<http://8.8.8.8/>", "<http://example.org/>", "<http://10.0.0.1/a\r\nX: y>"] {
            assert_eq!(Callback::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn timeouts() {
        assert_eq!(seconds(Some("Second-300")), 300);
        assert_eq!(seconds(Some("Second-infinite")), DEFAULT_SECS);
        assert_eq!(seconds(None), DEFAULT_SECS);
        assert_eq!(seconds(Some("Second-1")), 60);
    }
}
