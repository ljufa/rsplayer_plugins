//! Fetches and decodes one track on its own thread, a few seconds ahead of
//! playback: RSPlayer buffers only a fraction of a second, too little for a
//! network hiccup. Dropping the [`TrackStream`] ends the thread.

use std::io::Read;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Time, TimeBase, Timestamp};

use crate::source::{self, HttpSource};

/// A block is about 50 ms.
const BLOCKS_PER_SECOND: u32 = 20;
/// How far decoding runs ahead: 5 s.
const BUFFERED_BLOCKS: usize = 100;
/// Give up on a track after this many undecodable packets in a row.
const MAX_BAD_PACKETS: u32 = 100;

#[derive(Debug)]
pub enum Item {
    Duration(u64),
    Block(Block),
    End,
    Error(String),
}

#[derive(Debug)]
pub struct Block {
    pub rate: u32,
    pub channels: u16,
    /// Interleaved.
    pub samples: Vec<f32>,
    /// Position in the track at the end of the block.
    pub end_ms: u64,
}

pub struct TrackStream {
    pub items: Receiver<Item>,
}

impl TrackStream {
    pub fn open(uri: &str, start_ms: u64) -> std::io::Result<Self> {
        let (tx, items) = sync_channel(BUFFERED_BLOCKS);
        let uri = uri.to_string();
        std::thread::Builder::new().name("decode".into()).spawn(move || {
            let mut out = Output::new(tx, start_ms);
            let last = match run(&uri, start_ms, &mut out) {
                Ok(()) => Item::End,
                Err(Stop::Dropped) => return,
                Err(Stop::Failed(e)) => Item::Error(e),
            };
            if out.flush().is_ok() {
                let _ = out.tx.send(last);
            }
        })?;
        Ok(Self { items })
    }
}

enum Stop {
    /// Nobody listens any more.
    Dropped,
    Failed(String),
}

impl Stop {
    fn failed(e: impl std::fmt::Display) -> Self {
        Self::Failed(e.to_string())
    }
}

/// Cuts decoded audio into blocks.
struct Output {
    tx: SyncSender<Item>,
    rate: u32,
    channels: u16,
    samples: Vec<f32>,
    /// Where the audio in `samples` starts, in frames after `base_ms`.
    frames: u64,
    base_ms: u64,
}

impl Output {
    const fn new(tx: SyncSender<Item>, base_ms: u64) -> Self {
        Self {
            tx,
            rate: 0,
            channels: 0,
            samples: Vec::new(),
            frames: 0,
            base_ms,
        }
    }

    fn position_ms(&self) -> u64 {
        self.base_ms + self.frames * 1000 / u64::from(self.rate.max(1))
    }

    fn push(&mut self, rate: u32, channels: u16, samples: &[f32]) -> Result<(), Stop> {
        if rate == 0 || channels == 0 {
            return Err(Stop::failed("the stream has no audio format"));
        }
        if (rate, channels) != (self.rate, self.channels) {
            self.flush()?;
            self.base_ms = self.position_ms();
            self.frames = 0;
            (self.rate, self.channels) = (rate, channels);
        }
        self.samples.extend_from_slice(samples);
        let block = (rate / BLOCKS_PER_SECOND).max(1) as usize * usize::from(channels);
        while self.samples.len() >= block {
            let rest = self.samples.split_off(block);
            let samples = std::mem::replace(&mut self.samples, rest);
            self.send(samples)?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Stop> {
        let samples = std::mem::take(&mut self.samples);
        if samples.is_empty() { Ok(()) } else { self.send(samples) }
    }

    fn send(&mut self, samples: Vec<f32>) -> Result<(), Stop> {
        self.frames += (samples.len() / usize::from(self.channels)) as u64;
        let block = Block {
            rate: self.rate,
            channels: self.channels,
            samples,
            end_ms: self.position_ms(),
        };
        self.item(Item::Block(block))
    }

    fn item(&self, item: Item) -> Result<(), Stop> {
        self.tx.send(item).map_err(|_| Stop::Dropped)
    }
}

fn run(uri: &str, start_ms: u64, out: &mut Output) -> Result<(), Stop> {
    let opened = HttpSource::open(source::agent(), uri).map_err(Stop::failed)?;
    let content_type = opened.content_type.unwrap_or_default();
    log::debug!("content type {content_type:?}");
    if let Some((rate, channels)) = l16_format(&content_type) {
        return raw_l16(opened.source, rate, channels, start_ms, out);
    }
    decode(opened.source, uri, &content_type, start_ms, out)
}

/// The format of an `audio/L16;rate=44100;channels=2` stream.
fn l16_format(content_type: &str) -> Option<(u32, u16)> {
    let mut parts = content_type.split(';').map(str::trim);
    if !parts.next()?.eq_ignore_ascii_case("audio/l16") {
        return None;
    }
    let (mut rate, mut channels) = (44_100, 2);
    for (key, value) in parts.filter_map(|p| p.split_once('=')) {
        match key.trim().to_ascii_lowercase().as_str() {
            "rate" => rate = value.trim().parse().ok()?,
            "channels" => channels = value.trim().parse().ok()?,
            _ => {}
        }
    }
    ((8_000..=768_000).contains(&rate) && (1..=8).contains(&channels)).then_some((rate, channels))
}

/// Headerless 16-bit big-endian PCM, what servers transcode to for DLNA.
fn raw_l16(mut source: HttpSource, rate: u32, channels: u16, start_ms: u64, out: &mut Output) -> Result<(), Stop> {
    use std::io::{Seek, SeekFrom};
    use symphonia::core::io::MediaSource;

    let frame = u64::from(channels) * 2;
    if let Some(len) = source.byte_len() {
        out.item(Item::Duration(len / frame * 1000 / u64::from(rate)))?;
    }
    let skip = start_ms * u64::from(rate) / 1000 * frame;
    if skip > 0 && (!source.is_seekable() || source.seek(SeekFrom::Start(skip)).is_err()) {
        std::io::copy(&mut source.by_ref().take(skip), &mut std::io::sink()).map_err(Stop::failed)?;
    }
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        let wanted = frame * u64::from(rate / BLOCKS_PER_SECOND);
        source.by_ref().take(wanted).read_to_end(&mut bytes).map_err(Stop::failed)?;
        bytes.truncate(bytes.len() / frame as usize * frame as usize);
        if bytes.is_empty() {
            return Ok(());
        }
        let samples: Vec<f32> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| f32::from(i16::from_be_bytes(*b)) / 32_768.0)
            .collect();
        out.push(rate, channels, &samples)?;
    }
}

fn hint(uri: &str, content_type: &str) -> Hint {
    let mut hint = Hint::new();
    let mime = content_type.split(';').next().unwrap_or_default().trim();
    if mime.starts_with("audio/") {
        hint.mime_type(mime);
    }
    let path = uri.split(['?', '#']).next().unwrap_or_default();
    if let Some((_, extension)) = path.rsplit('/').next().and_then(|name| name.rsplit_once('.')) {
        hint.with_extension(extension);
    }
    hint
}

fn decode(source: HttpSource, uri: &str, content_type: &str, start_ms: u64, out: &mut Output) -> Result<(), Stop> {
    let stream = MediaSourceStream::new(Box::new(source), MediaSourceStreamOptions::default());
    let mut reader = symphonia::default::get_probe()
        .probe(&hint(uri, content_type), stream, FormatOptions::default(), MetadataOptions::default())
        .map_err(|e| Stop::Failed(format!("not a supported audio format ({e})")))?;
    let track = reader
        .default_track(TrackType::Audio)
        .ok_or_else(|| Stop::failed("no audio track in the stream"))?;
    let track_id = track.id;
    let time_base = track.time_base;
    let ms = |ts: Timestamp| to_ms(time_base, ts);
    if let Some(duration) = track
        .num_frames
        .and_then(|n| i64::try_from(n).ok())
        .and_then(|n| ms(Timestamp::new(n)))
        .filter(|d| *d > 0)
    {
        out.item(Item::Duration(duration))?;
    }
    let Some(CodecParameters::Audio(params)) = track.codec_params.as_ref() else {
        return Err(Stop::failed("no audio track in the stream"));
    };
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(|e| Stop::Failed(format!("no decoder for this format ({e})")))?;

    if start_ms > 0 {
        let secs = i64::try_from(start_ms / 1000).unwrap_or(i64::MAX);
        let nanos = u32::try_from(start_ms % 1000).unwrap_or(0) * 1_000_000;
        let to = SeekTo::Time {
            time: Time::try_new(secs, nanos).unwrap_or(Time::ZERO),
            track_id: Some(track_id),
        };
        // An unseekable stream is decoded from its start, and what comes
        // before the position is dropped below.
        if let Err(e) = reader.seek(SeekMode::Accurate, to) {
            log::debug!("cannot seek ({e}), skipping forward instead");
        }
        decoder.reset();
    }

    let mut bad_packets = 0;
    let mut samples: Vec<f32> = Vec::new();
    let mut skipping = start_ms > 0;
    loop {
        let packet = match reader.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => return Ok(()),
            Err(Error::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(Stop::failed(e)),
        };
        if packet.track_id != track_id {
            continue;
        }
        let audio = match decoder.decode(&packet) {
            Ok(audio) => audio,
            Err(Error::DecodeError(e)) => {
                bad_packets += 1;
                if bad_packets > MAX_BAD_PACKETS {
                    return Err(Stop::failed(e));
                }
                continue;
            }
            Err(e) => return Err(Stop::failed(e)),
        };
        bad_packets = 0;
        let rate = audio.spec().rate();
        let channels = u16::try_from(audio.spec().channels().count()).unwrap_or(0);
        audio.copy_to_vec_interleaved(&mut samples);
        let mut from = 0;
        if skipping {
            // Frames of this packet before the wanted position.
            let packet_ms = ms(packet.pts).unwrap_or(start_ms);
            let early = start_ms.saturating_sub(packet_ms) * u64::from(rate) / 1000 * u64::from(channels);
            from = usize::try_from(early).unwrap_or(usize::MAX);
            if from >= samples.len() {
                continue;
            }
            skipping = false;
        }
        out.push(rate, channels, &samples[from..])?;
    }
}

fn to_ms(time_base: Option<TimeBase>, ts: Timestamp) -> Option<u64> {
    let time = time_base?.calc_time(ts)?;
    u64::try_from(time.as_millis()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l16_formats() {
        assert_eq!(l16_format("audio/L16;rate=48000;channels=1"), Some((48_000, 1)));
        assert_eq!(l16_format("audio/l16"), Some((44_100, 2)));
        assert_eq!(l16_format("audio/L16;rate=0"), None);
        assert_eq!(l16_format("audio/flac"), None);
    }

    #[test]
    fn cuts_blocks_and_counts_time() {
        let (tx, rx) = sync_channel(10);
        let mut out = Output::new(tx, 2000);
        assert!(out.push(1000, 2, &[0.0; 220]).is_ok());
        assert!(out.flush().is_ok());
        let ends: Vec<(usize, u64)> = rx
            .try_iter()
            .map(|i| match i {
                Item::Block(b) => (b.samples.len(), b.end_ms),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(ends, [(100, 2050), (100, 2100), (20, 2110)]);
    }
}
