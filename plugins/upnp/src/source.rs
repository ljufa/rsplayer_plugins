//! The HTTP stream of a track: seekable when the server supports byte
//! ranges (media servers and streaming services do), else read once from
//! start to end (live streams, transcoders).

use std::io::{self, Read, Seek, SeekFrom};
use std::time::Duration;

use symphonia::core::io::MediaSource;
use ureq::Agent;
use ureq::http::HeaderMap;

/// Shorter forward seeks read on instead of opening a new connection.
const FORWARD_SKIP_LIMIT: u64 = 512 * 1024;
const MAX_REOPEN_ATTEMPTS: u32 = 3;

type Body = Box<dyn Read + Send + Sync>;

pub struct HttpSource {
    agent: Agent,
    url: String,
    len: Option<u64>,
    ranges: bool,
    pos: u64,
    body: Option<Body>,
}

pub struct Opened {
    pub source: HttpSource,
    pub content_type: Option<String>,
}

pub fn agent() -> Agent {
    Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(20)))
        .build()
        .into()
}

impl HttpSource {
    pub fn open(agent: Agent, url: &str) -> io::Result<Opened> {
        let resp = agent
            .get(url)
            .header("accept", "*/*")
            .header("range", "bytes=0-")
            .call()
            .map_err(io::Error::other)?;
        let (len, ranges) = extent(resp.status().as_u16(), resp.headers());
        let content_type = header(resp.headers(), "content-type").map(str::to_string);
        Ok(Opened {
            source: Self {
                agent,
                url: url.to_string(),
                len,
                ranges,
                pos: 0,
                body: Some(Box::new(resp.into_body().into_reader())),
            },
            content_type,
        })
    }

    fn reopen(&self) -> io::Result<Body> {
        let resp = self
            .agent
            .get(&self.url)
            .header("accept", "*/*")
            .header("range", format!("bytes={}-", self.pos))
            .call()
            .map_err(io::Error::other)?;
        if resp.status().as_u16() != 206 && self.pos != 0 {
            return Err(io::Error::other("the server ignored a range request"));
        }
        Ok(Box::new(resp.into_body().into_reader()))
    }
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// The total length, and whether the server serves ranges.
fn extent(status: u16, headers: &HeaderMap) -> (Option<u64>, bool) {
    let positive = |text: &str| text.trim().parse::<u64>().ok().filter(|n| *n > 0);
    if status == 206 {
        let total = header(headers, "content-range")
            .and_then(|v| v.rsplit_once('/'))
            .and_then(|(_, total)| positive(total));
        return (total, total.is_some());
    }
    let len = header(headers, "content-length").and_then(positive);
    let accepts = header(headers, "accept-ranges").is_some_and(|v| v.trim().eq_ignore_ascii_case("bytes"));
    (len, len.is_some() && accepts)
}

impl Read for HttpSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.len.is_some_and(|len| self.pos >= len) {
            return Ok(0);
        }
        let mut attempts = 0;
        loop {
            let result = match self.body.as_mut() {
                Some(body) => body.read(buf),
                None => match self.reopen() {
                    Ok(body) => {
                        self.body = Some(body);
                        continue;
                    }
                    Err(e) => Err(e),
                },
            };
            let error = match result {
                Ok(0) if !self.ranges => return Ok(0),
                Ok(0) => io::Error::new(io::ErrorKind::UnexpectedEof, "the server closed the connection early"),
                Ok(n) => {
                    self.pos += n as u64;
                    return Ok(n);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => e,
            };
            attempts += 1;
            if !self.ranges || attempts > MAX_REOPEN_ATTEMPTS {
                return Err(error);
            }
            // Servers drop connections that idle during a pause.
            log::debug!("stream interrupted at byte {} ({error}), reconnecting", self.pos);
            self.body = None;
            if attempts > 1 {
                std::thread::sleep(Duration::from_millis(300));
            }
        }
    }
}

impl Seek for HttpSource {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(offset) => self.len.and_then(|len| len.checked_add_signed(offset)),
            SeekFrom::Current(offset) => self.pos.checked_add_signed(offset),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek outside the stream"))?;
        if target == self.pos {
            return Ok(target);
        }
        if !self.ranges {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "the stream is not seekable"));
        }
        if self.body.is_some() && target > self.pos && target - self.pos <= FORWARD_SKIP_LIMIT {
            let skip = target - self.pos;
            io::copy(&mut self.by_ref().take(skip), &mut io::sink())?;
        }
        if self.pos != target {
            self.body = None;
            self.pos = target;
        }
        Ok(target)
    }
}

impl MediaSource for HttpSource {
    fn is_seekable(&self) -> bool {
        self.ranges
    }

    fn byte_len(&self) -> Option<u64> {
        self.len
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        pairs.iter().map(|(k, v)| (k.parse().unwrap(), v.parse().unwrap())).collect()
    }

    #[test]
    fn length_and_ranges() {
        assert_eq!(extent(206, &headers(&[("content-range", "bytes 0-9/10")])), (Some(10), true));
        assert_eq!(extent(206, &headers(&[("content-range", "bytes 0-9/*")])), (None, false));
        assert_eq!(extent(200, &headers(&[("content-length", "10")])), (Some(10), false));
        assert_eq!(
            extent(200, &headers(&[("content-length", "10"), ("accept-ranges", "bytes")])),
            (Some(10), true)
        );
        assert_eq!(extent(200, &headers(&[])), (None, false));
    }
}
