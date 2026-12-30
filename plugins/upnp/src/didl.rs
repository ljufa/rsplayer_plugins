//! DIDL-Lite track metadata, UPnP times and XML escaping.

use roxmltree::{Document, Node};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackInfo {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub genre: Option<String>,
    pub track_number: Option<String>,
    pub art_url: Option<String>,
    pub duration_ms: Option<u64>,
}

/// Reads what a control app says about `uri`. Apps differ in what they
/// send, down to nothing: the title then comes from the URI.
pub fn parse(metadata: &str, uri: &str) -> TrackInfo {
    let mut info = Document::parse(metadata.trim()).map(|doc| from_document(&doc)).unwrap_or_default();
    if info.title.is_none() {
        info.title = title_from_uri(uri);
    }
    info
}

fn from_document(doc: &Document) -> TrackInfo {
    let Some(item) = doc.descendants().find(|n| n.is_element() && n.tag_name().name() == "item") else {
        return TrackInfo::default();
    };
    let elements = |name: &'static str| item.children().filter(move |n| n.tag_name().name() == name);
    let text = |name: &'static str| elements(name).find_map(|n| node_text(&n));
    // An item may list several artists by role; the performer is the one to show.
    let performer = elements("artist")
        .find(|n| n.attribute_node_role() == Some("Performer"))
        .and_then(|n| node_text(&n));
    TrackInfo {
        title: text("title"),
        artist: performer.or_else(|| text("artist")).or_else(|| text("creator")),
        album: text("album"),
        genre: text("genre"),
        track_number: text("originalTrackNumber"),
        art_url: text("albumArtURI").filter(|u| u.starts_with("http://") || u.starts_with("https://")),
        duration_ms: elements("res")
            .find_map(|n| n.attribute("duration").and_then(parse_time))
            .filter(|ms| *ms > 0),
    }
}

trait Role {
    fn attribute_node_role(&self) -> Option<&str>;
}

impl Role for Node<'_, '_> {
    /// `role` or `upnp:role`.
    fn attribute_node_role(&self) -> Option<&str> {
        self.attributes().find(|a| a.name() == "role").map(|a| a.value())
    }
}

fn node_text(node: &Node) -> Option<String> {
    node.text().map(str::trim).filter(|t| !t.is_empty()).map(str::to_string)
}

fn title_from_uri(uri: &str) -> Option<String> {
    let path = uri.split(['?', '#']).next()?;
    let (_, rest) = path.split_once("://")?;
    let name = rest.split_once('/')?.1.rsplit('/').next()?;
    let name = percent_decode(name);
    (!name.is_empty()).then_some(name)
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%')
            .then(|| bytes.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        if let Some(byte) = hex {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `H+:MM:SS[.F+]` (also `.F0/F1`) to milliseconds.
pub fn parse_time(text: &str) -> Option<u64> {
    let (clock, fraction) = match text.trim().split_once('.') {
        Some((clock, fraction)) => (clock, Some(fraction)),
        None => (text.trim(), None),
    };
    let mut parts = clock.split(':');
    let hours: u64 = parts.next()?.parse().ok()?;
    let minutes: u64 = parts.next()?.parse().ok().filter(|m| *m < 60)?;
    let seconds: u64 = parts.next()?.parse().ok().filter(|s| *s < 60)?;
    if parts.next().is_some() {
        return None;
    }
    let millis = match fraction {
        None => 0,
        Some(f) => match f.split_once('/') {
            Some((a, b)) => a.parse::<u64>().ok()?.checked_mul(1000)?.checked_div(b.parse().ok()?)?,
            None => {
                let digits: String = f.chars().chain("000".chars()).take(3).collect();
                digits.parse().ok()?
            }
        },
    };
    let total = hours.checked_mul(3600)?.checked_add(minutes * 60 + seconds)?;
    total.checked_mul(1000)?.checked_add(millis)
}

pub fn format_time(ms: u64) -> String {
    let s = ms / 1000;
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Not allowed in XML 1.0.
            c if c < ' ' && !matches!(c, '\t' | '\n' | '\r') => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_didl_item() {
        let didl = r#"<DIDL-Lite xmlns="urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:upnp="urn:schemas-upnp-org:metadata-1-0/upnp/"><item id="1" parentID="0" restricted="1"><dc:title>A &amp; B</dc:title><dc:creator>Creator</dc:creator><upnp:artist role="Composer">Composer</upnp:artist><upnp:artist role="Performer">Performer</upnp:artist><upnp:album>Album</upnp:album><upnp:originalTrackNumber>3</upnp:originalTrackNumber><upnp:albumArtURI>http://nas/a.jpg</upnp:albumArtURI><res protocolInfo="http-get:*:audio/flac:*" duration="0:03:25.500">http://nas/1.flac</res></item></DIDL-Lite>"#;
        let info = parse(didl, "http://nas/1.flac");
        assert_eq!(info.title.as_deref(), Some("A & B"));
        assert_eq!(info.artist.as_deref(), Some("Performer"));
        assert_eq!(info.album.as_deref(), Some("Album"));
        assert_eq!(info.track_number.as_deref(), Some("3"));
        assert_eq!(info.art_url.as_deref(), Some("http://nas/a.jpg"));
        assert_eq!(info.duration_ms, Some(205_500));
    }

    #[test]
    fn falls_back_to_the_file_name() {
        for metadata in ["", "not xml", "<DIDL-Lite/>"] {
            assert_eq!(
                parse(metadata, "http://nas:80/m/My%20Song.flac?x=1").title.as_deref(),
                Some("My Song.flac")
            );
        }
        assert_eq!(parse("", "http://nas").title, None);
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%é"), "%é");
    }

    #[test]
    fn times() {
        assert_eq!(parse_time("0:03:25"), Some(205_000));
        assert_eq!(parse_time("00:00:01.5"), Some(1500));
        assert_eq!(parse_time("1:00:00.1/2"), Some(3_600_500));
        assert_eq!(parse_time("0:00:01.1/0"), None);
        assert_eq!(parse_time("NOT_IMPLEMENTED"), None);
        assert_eq!(parse_time("0:61:00"), None);
        assert_eq!(format_time(3_725_999), "1:02:05");
    }

    #[test]
    fn escapes() {
        assert_eq!(escape("<a b=\"c\">&'\u{1}"), "&lt;a b=&quot;c&quot;&gt;&amp;&apos;");
    }
}
