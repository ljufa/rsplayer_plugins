//! The HTTP server control apps talk to: descriptions, SOAP actions and
//! event subscriptions. Small on purpose: one request per connection.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::events::{Granted, Subscriptions};
use crate::net::is_local;
use crate::upnp::{self, Actions, Service};

const MAX_HEAD: u64 = 16 * 1024;
const MAX_BODY: usize = 1024 * 1024;
const MAX_CONNECTIONS: usize = 32;
const TIMEOUT: Duration = Duration::from_secs(10);

pub const SERVER: &str = concat!("Linux/1.0 UPnP/1.0 RSPlayer-UPnP/", env!("CARGO_PKG_VERSION"));

pub struct Server {
    pub name: String,
    pub uuid: String,
    pub actions: Actions,
    pub subscriptions: Arc<Subscriptions>,
}

#[derive(Debug, Default)]
struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

struct Response {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: String,
}

impl Response {
    const fn status(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: String::new(),
        }
    }

    const fn xml(status: u16, body: String) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body,
        }
    }
}

/// Listens on `port`, or on any free one when it is taken.
pub fn bind(port: u16) -> io::Result<TcpListener> {
    TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).or_else(|e| {
        log::warn!("port {port} is not available ({e}), using another one");
        TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0))
    })
}

impl Server {
    pub fn run(self: Arc<Self>, listener: &TcpListener) {
        let open = Arc::new(AtomicUsize::new(0));
        for stream in listener.incoming() {
            let Ok(stream) = stream else {
                // Out of file descriptors, for example: do not spin.
                std::thread::sleep(Duration::from_millis(100));
                continue;
            };
            let local = matches!(stream.peer_addr().map(|a| a.ip()), Ok(IpAddr::V4(ip)) if is_local(ip));
            if !local || open.load(Ordering::Acquire) >= MAX_CONNECTIONS {
                continue;
            }
            let guard = Guard::new(&open);
            let server = self.clone();
            let spawned = std::thread::Builder::new().name("http".into()).spawn(move || {
                let _guard = guard;
                if let Err(e) = server.serve(stream) {
                    log::debug!("http: {e}");
                }
            });
            if let Err(e) = spawned {
                log::warn!("http: {e}");
            }
        }
    }

    fn serve(&self, mut stream: TcpStream) -> io::Result<()> {
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.set_write_timeout(Some(TIMEOUT))?;
        let mut reader = BufReader::new(stream.try_clone()?);
        let (response, head) = match read_request(&mut reader, &mut stream) {
            Ok(request) => {
                log::debug!("{} {}", request.method, request.path);
                (self.answer(&request), request.method == "HEAD")
            }
            Err(e) if e.kind() == io::ErrorKind::InvalidData => (Response::status(400), false),
            Err(e) => return Err(e),
        };
        write_response(&mut stream, &response, head)
    }

    fn answer(&self, request: &Request) -> Response {
        let path = request.path.split('?').next().unwrap_or_default();
        let service = |prefix: &str, suffix: &str| {
            path.strip_prefix(prefix)
                .and_then(|p| p.strip_suffix(suffix))
                .and_then(Service::from_name)
        };
        match request.method.as_str() {
            "GET" | "HEAD" => {
                if path == "/description.xml" {
                    Response::xml(200, upnp::description(&self.name, &self.uuid))
                } else if let Some(s) = service("/scpd/", ".xml") {
                    Response::xml(200, upnp::scpd(s))
                } else {
                    Response::status(404)
                }
            }
            "POST" => match service("/control/", "") {
                Some(s) => self.control(s, request),
                None => Response::status(404),
            },
            "SUBSCRIBE" => match service("/event/", "") {
                Some(s) => self.subscribe(s, request),
                None => Response::status(404),
            },
            "UNSUBSCRIBE" => match request.header("SID").map(|sid| self.subscriptions.unsubscribe(sid)) {
                Some(Ok(())) => Response::status(200),
                Some(Err(status)) => Response::status(status),
                None => Response::status(412),
            },
            _ => Response::status(405),
        }
    }

    /// The SOAPACTION header is required, also because a web page cannot
    /// send it here without this server's consent (CORS).
    fn control(&self, service: Service, request: &Request) -> Response {
        let action = request
            .header("SOAPACTION")
            .map(|v| v.trim().trim_matches('"'))
            .and_then(|v| v.rsplit_once('#'))
            .map(|(_, action)| action)
            .filter(|a| !a.is_empty() && a.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        let Some(action) = action else {
            return Response::status(400);
        };
        let (status, body) = self.actions.soap(service, action, &request.body);
        let mut response = Response::xml(status, body);
        response.headers.push(("EXT", String::new()));
        response
    }

    fn subscribe(&self, service: Service, request: &Request) -> Response {
        let timeout = request.header("TIMEOUT");
        let granted = match (request.header("SID"), request.header("CALLBACK")) {
            (Some(sid), None) => self.subscriptions.renew(sid, timeout),
            (None, Some(callback)) => self.subscriptions.subscribe(service, callback, timeout),
            _ => Err(400),
        };
        match granted {
            Ok(Granted { sid, seconds }) => Response {
                headers: vec![("SID", sid), ("TIMEOUT", format!("Second-{seconds}"))],
                ..Response::status(200)
            },
            Err(status) => Response::status(status),
        }
    }
}

struct Guard(Arc<AtomicUsize>);

impl Guard {
    fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::AcqRel);
        Self(count.clone())
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn invalid(text: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text)
}

fn read_request(reader: &mut impl BufRead, writer: &mut impl Write) -> io::Result<Request> {
    let mut head = reader.by_ref().take(MAX_HEAD);
    let mut line = String::new();
    head.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (Some(method), Some(path)) = (parts.next(), parts.next()) else {
        return Err(invalid("no request line"));
    };
    let mut request = Request {
        method: method.to_string(),
        // Some apps send the full URL.
        path: path
            .strip_prefix("http://")
            .and_then(|p| p.find('/').map(|i| p[i..].to_string()))
            .unwrap_or_else(|| path.to_string()),
        ..Request::default()
    };
    loop {
        line.clear();
        if head.read_line(&mut line)? == 0 {
            return Err(invalid("header not finished"));
        }
        let text = line.trim_end();
        if text.is_empty() {
            break;
        }
        if let Some((name, value)) = text.split_once(':') {
            request.headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    if request.header("EXPECT").is_some_and(|v| v.eq_ignore_ascii_case("100-continue")) {
        writer.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
    }
    let body = if request.header("TRANSFER-ENCODING").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        read_chunked(reader)?
    } else {
        let length = match request.header("CONTENT-LENGTH") {
            Some(v) => v.parse::<usize>().map_err(|_| invalid("bad length"))?,
            None => 0,
        };
        if length > MAX_BODY {
            return Err(invalid("body too large"));
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body)?;
        body
    };
    request.body = String::from_utf8_lossy(&body).into_owned();
    Ok(request)
}

fn read_chunked(reader: &mut impl BufRead) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let mut line = String::new();
        reader.by_ref().take(256).read_line(&mut line)?;
        let size = line.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size, 16).map_err(|_| invalid("bad chunk"))?;
        if size > MAX_BODY - body.len() {
            return Err(invalid("body too large"));
        }
        if size == 0 {
            return Ok(body);
        }
        let start = body.len();
        body.resize(start + size, 0);
        reader.read_exact(&mut body[start..])?;
        reader.read_exact(&mut [0; 2])?;
    }
}

const fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        412 => "Precondition Failed",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

fn write_response(stream: &mut impl Write, response: &Response, head: bool) -> io::Result<()> {
    use std::fmt::Write as _;
    let mut out = format!("HTTP/1.1 {} {}\r\nSERVER: {SERVER}\r\n", response.status, reason(response.status));
    for (name, value) in &response.headers {
        let _ = write!(out, "{name}: {value}\r\n");
    }
    if !response.body.is_empty() {
        out.push_str("CONTENT-TYPE: text/xml; charset=\"utf-8\"\r\n");
    }
    let _ = write!(out, "CONTENT-LENGTH: {}\r\nCONNECTION: close\r\n\r\n", response.body.len());
    if !head {
        out.push_str(&response.body);
    }
    stream.write_all(out.as_bytes())?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> io::Result<Request> {
        read_request(&mut text.as_bytes(), &mut io::sink())
    }

    #[test]
    fn requests() {
        let r = read("POST http://h:1/control/AVTransport HTTP/1.1\r\nSoapAction: \"x#Play\"\r\nContent-Length: 3\r\n\r\nabcdef").unwrap();
        assert_eq!((r.method.as_str(), r.path.as_str()), ("POST", "/control/AVTransport"));
        assert_eq!(r.header("SOAPACTION"), Some("\"x#Play\""));
        assert_eq!(r.body, "abc");
        let r = read("POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2;x\r\nde\r\n0\r\n\r\n").unwrap();
        assert_eq!(r.body, "abcde");
    }

    #[test]
    fn bad_requests() {
        assert!(read("").is_err());
        assert!(read("GET / HTTP/1.1\r\nA: b\r\n").is_err());
        assert!(read("POST / HTTP/1.1\r\nContent-Length: 99999999\r\n\r\n").is_err());
        assert!(read("POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\n").is_err());
        assert!(read(&format!("GET / HTTP/1.1\r\nA: {}\r\n\r\n", "x".repeat(20_000))).is_err());
    }
}
