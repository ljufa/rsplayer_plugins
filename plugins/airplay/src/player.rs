//! What plays, and the audio stream to RSPlayer. The library's callbacks
//! and RSPlayer's controls arrive as messages on one thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use base64::Engine;
use rsplayer_plugin_sdk::{AudioWriter, Clock, ControlAction, ControlParams, Host, PlaybackState, SampleFormat, Track};
use shairplay::{AudioFormat, AudioHandler, AudioSession, RemoteCommand, RemoteControl, ShairplayError, TrackMetadata};

use crate::smoother::{DELAY, Smoother};

/// No audio for this long: the phone paused. (The library reports a flush
/// only with the next packet.) Leaves time to play out what was sent.
const PAUSE_GAP: Duration = Duration::from_millis(DELAY.as_millis() as u64 + 400);
/// After RSPlayer paused or took the output back, audio is ignored until
/// the phone was silent this long, i.e. really paused.
const RESUME_GAP: Duration = Duration::from_millis(500);
/// Progress is in RTP time, which classic AirPlay runs at this rate.
const RTP_RATE: u64 = 44_100;
/// The cover travels inside the now-playing message.
const MAX_COVER_BYTES: usize = 1024 * 1024;

pub enum Message {
    Start { id: u64, rate: u32, channels: u16 },
    Audio { id: u64, samples: Vec<f32> },
    Flush { id: u64 },
    End { id: u64 },
    Metadata(Track),
    /// A data URL.
    Cover(String),
    Progress { position_ms: u64, duration_ms: u64 },
    Volume(u8),
    Remote(Arc<dyn RemoteControl>),
    Control(ControlParams),
    Shutdown,
}

/// The library's callbacks.
pub struct Handler {
    messages: Sender<Message>,
    next_id: AtomicU64,
}

impl Handler {
    pub fn new(messages: Sender<Message>) -> Self {
        Self {
            messages,
            next_id: AtomicU64::new(1),
        }
    }

    fn send(&self, message: Message) {
        let _ = self.messages.send(message);
    }
}

/// AirPlay's volume is -30 to 0 dB, linear in the phone's slider, and -144
/// for mute.
fn volume_percent(db: f32) -> u8 {
    ((db + 30.0) / 30.0 * 100.0).round().clamp(0.0, 100.0) as u8
}

fn progress(start: u32, current: u32, end: u32) -> (u64, u64) {
    let ms = |to: u32| u64::from(to.wrapping_sub(start)) * 1000 / RTP_RATE;
    // The current position can be slightly before the start.
    let position = if current.wrapping_sub(start) > u32::MAX / 2 { 0 } else { ms(current) };
    (position, ms(end))
}

fn track(meta: &TrackMetadata) -> Track {
    let part = |t: &Option<String>| t.clone().filter(|t| !t.trim().is_empty());
    let (title, artist, album) = (part(&meta.title), part(&meta.artist), part(&meta.album));
    let name = |t: &Option<String>| t.clone().unwrap_or_default();
    Track {
        uri: format!("airplay:{}/{}/{}", name(&artist), name(&album), name(&title)),
        // Some apps send blank fields.
        title: title.or_else(|| Some("AirPlay".into())),
        artist,
        album,
        duration_ms: meta.duration_ms.filter(|d| *d > 0).map(u64::from),
        ..Track::default()
    }
}

impl AudioHandler for Handler {
    fn audio_init(&self, format: AudioFormat) -> Box<dyn AudioSession> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.send(Message::Start {
            id,
            rate: format.sample_rate,
            channels: u16::from(format.channels),
        });
        Box::new(Session {
            id,
            messages: self.messages.clone(),
        })
    }

    fn on_volume(&self, volume: f32) {
        self.send(Message::Volume(volume_percent(volume)));
    }

    fn on_metadata(&self, metadata: &TrackMetadata) {
        self.send(Message::Metadata(track(metadata)));
    }

    fn on_coverart(&self, image: &[u8]) {
        if image.is_empty() || image.len() > MAX_COVER_BYTES {
            log::info!("cover of {} bytes ignored", image.len());
            return;
        }
        let kind = if image.starts_with(b"\x89PNG") { "png" } else { "jpeg" };
        let data = base64::engine::general_purpose::STANDARD.encode(image);
        self.send(Message::Cover(format!("data:image/{kind};base64,{data}")));
    }

    fn on_progress(&self, start: u32, current: u32, end: u32) {
        let (position_ms, duration_ms) = progress(start, current, end);
        self.send(Message::Progress { position_ms, duration_ms });
    }

    fn on_remote_control(&self, remote: Arc<dyn RemoteControl>) {
        self.send(Message::Remote(remote));
    }

    fn on_client_connected(&self, _addr: &str) {
        log::info!("a device connected");
    }

    fn on_client_disconnected(&self, _addr: &str) {
        log::info!("a device disconnected");
    }

    fn on_error(&self, error: &ShairplayError) {
        log::warn!("AirPlay error: {error}");
    }
}

struct Session {
    id: u64,
    messages: Sender<Message>,
}

impl AudioSession for Session {
    fn audio_process(&mut self, samples: &[f32]) {
        let _ = self.messages.send(Message::Audio {
            id: self.id,
            samples: samples.to_vec(),
        });
    }

    fn audio_flush(&mut self) {
        let _ = self.messages.send(Message::Flush { id: self.id });
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.messages.send(Message::End { id: self.id });
    }
}

/// The phone's audio stream.
#[derive(Clone, Copy)]
struct Stream {
    id: u64,
    rate: u32,
    channels: u16,
}

pub struct Player {
    host: Host,
    /// Commands to the phone, on their own thread: each may take seconds.
    commands: Sender<(Arc<dyn RemoteControl>, RemoteCommand)>,
    remote: Option<Arc<dyn RemoteControl>>,
    stream: Option<Stream>,
    smoother: Smoother,
    /// Open while playing.
    writer: Option<AudioWriter>,
    ignoring: bool,
    last_audio: Option<Instant>,
    track: Option<Track>,
    cover: Option<String>,
    volume: Option<u8>,
    position_ms: u64,
    position_at: Instant,
    duration_ms: Option<u64>,
    reported: Instant,
}

impl Player {
    pub fn new(host: Host) -> Result<Self, String> {
        let (commands, queue) = mpsc::channel();
        std::thread::Builder::new()
            .name("remote".into())
            .spawn(move || send_commands(&queue))
            .map_err(|e| e.to_string())?;
        let now = Instant::now();
        Ok(Self {
            host,
            commands,
            remote: None,
            stream: None,
            smoother: Smoother::default(),
            writer: None,
            ignoring: false,
            last_audio: None,
            track: None,
            cover: None,
            volume: None,
            position_ms: 0,
            position_at: now,
            duration_ms: None,
            reported: now,
        })
    }

    pub fn run(mut self, messages: &Receiver<Message>) {
        loop {
            let now = Instant::now();
            let wait = match (self.smoother.next_due(), &self.writer) {
                (Some(due), _) => due.saturating_duration_since(now),
                (None, Some(_)) => Duration::from_millis(50),
                (None, None) => Duration::from_secs(1),
            };
            match messages.recv_timeout(wait) {
                Ok(Message::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(message) => self.handle(message),
                Err(RecvTimeoutError::Timeout) => {}
            }
            self.tick(Instant::now());
        }
        self.end();
    }

    fn is_current(&self, id: u64) -> bool {
        self.stream.is_some_and(|s| s.id == id)
    }

    fn handle(&mut self, message: Message) {
        match message {
            Message::Start { id, rate, channels } => {
                log::info!("Stream: {rate} Hz, {channels} channels");
                // The format may differ from the last stream's.
                self.writer = None;
                self.smoother.clear();
                self.ignoring = false;
                self.last_audio = None;
                self.stream = Some(Stream { id, rate, channels });
            }
            Message::Audio { id, samples } if self.is_current(id) => self.audio(samples),
            Message::Flush { id } if self.is_current(id) => self.smoother.clear(),
            Message::End { id } if self.is_current(id) => {
                log::info!("Session ended");
                self.end();
            }
            // From a stream that was replaced.
            Message::Audio { .. } | Message::Flush { .. } | Message::End { .. } => {}
            Message::Metadata(track) => {
                log::info!("Track: {}", track.title.as_deref().unwrap_or("(no title)"));
                if self.track.as_ref().is_none_or(|t| t.album != track.album || t.artist != track.artist) {
                    self.cover = None;
                }
                self.duration_ms = track.duration_ms;
                self.track = Some(track);
                self.report_track();
            }
            Message::Cover(url) => {
                self.cover = Some(url);
                self.report_track();
            }
            Message::Progress { position_ms, duration_ms } => {
                self.duration_ms = (duration_ms > 0).then_some(duration_ms);
                self.set_position(position_ms);
                self.report_position();
            }
            Message::Volume(percent) => {
                self.volume = Some(percent);
                if self.writer.is_some() {
                    let _ = self.host.volume(percent);
                }
            }
            Message::Remote(remote) => self.remote = Some(remote),
            Message::Control(control) => self.control(&control),
            Message::Shutdown => {}
        }
    }

    fn audio(&mut self, samples: Vec<f32>) {
        let Some(stream) = self.stream else { return };
        let now = Instant::now();
        let silent_for = self.last_audio.map_or(Duration::MAX, |t| now - t);
        self.last_audio = Some(now);
        if self.ignoring {
            if silent_for < RESUME_GAP {
                return;
            }
            self.ignoring = false;
        }
        if self.writer.is_none() && !self.open(stream) {
            return;
        }
        let frames = samples.len() / usize::from(stream.channels.max(1));
        let duration = Duration::from_secs_f64(frames as f64 / f64::from(stream.rate.max(1)));
        self.smoother.push(now, samples, duration);
    }

    fn open(&mut self, stream: Stream) -> bool {
        match self.host.open_audio(stream.rate, stream.channels, SampleFormat::F32le, Clock::Realtime) {
            Ok(writer) => {
                self.writer = Some(writer);
                self.position_at = Instant::now();
                self.report_track();
                let _ = self.host.playback_state(PlaybackState::Playing);
                self.report_position();
                if let Some(percent) = self.volume {
                    let _ = self.host.volume(percent);
                }
                true
            }
            Err(e) => {
                log::warn!("RSPlayer refused the stream: {e}");
                self.host.error(format!("AirPlay: {e}"));
                self.ignoring = true;
                self.command(RemoteCommand::Pause);
                false
            }
        }
    }

    fn tick(&mut self, now: Instant) {
        while let Some(samples) = self.smoother.pop(now) {
            let Some(writer) = &mut self.writer else { break };
            if let Err(e) = writer.write_f32(&samples) {
                log::debug!("audio stream closed: {e}");
                self.yield_output();
                return;
            }
        }
        if self.writer.is_none() {
            return;
        }
        if self.smoother.next_due().is_none() && self.last_audio.is_none_or(|t| now - t > PAUSE_GAP) {
            log::info!("Paused on the device");
            self.pause_output();
            return;
        }
        if now - self.reported >= Duration::from_secs(1) {
            self.report_position();
        }
    }

    fn control(&mut self, control: &ControlParams) {
        let playing = self.writer.is_some();
        match control.action {
            // Play and pause are one toggle on the phone.
            ControlAction::Play if !playing => {
                self.ignoring = false;
                self.command(RemoteCommand::Play);
            }
            ControlAction::Pause if playing => {
                self.ignoring = true;
                self.command(RemoteCommand::Pause);
                self.pause_output();
            }
            ControlAction::Yield => self.yield_output(),
            ControlAction::Next => self.command(RemoteCommand::NextTrack),
            ControlAction::Prev => self.command(RemoteCommand::PreviousTrack),
            ControlAction::Volume => {
                if let Some(percent) = control.volume_percent {
                    self.volume = Some(percent);
                    self.command(RemoteCommand::SetVolume(percent));
                }
            }
            // Classic AirPlay cannot seek: put the slider back.
            ControlAction::Seek => self.report_position(),
            ControlAction::Play | ControlAction::Pause | ControlAction::Unknown => {}
        }
    }

    fn command(&self, command: RemoteCommand) {
        match &self.remote {
            Some(remote) => {
                let _ = self.commands.send((remote.clone(), command));
            }
            None => log::info!("the device offers no remote control: {command:?} dropped"),
        }
    }

    /// RSPlayer plays something else now: pause the phone.
    fn yield_output(&mut self) {
        if self.writer.is_none() {
            return;
        }
        self.set_position(self.position());
        self.writer = None;
        self.smoother.clear();
        self.ignoring = true;
        self.command(RemoteCommand::Pause);
    }

    fn pause_output(&mut self) {
        self.set_position(self.position());
        self.writer = None;
        self.smoother.clear();
        let _ = self.host.playback_state(PlaybackState::Paused);
        self.report_position();
    }

    fn end(&mut self) {
        if self.stream.take().is_none() {
            return;
        }
        self.writer = None;
        self.smoother.clear();
        self.remote = None;
        self.track = None;
        self.cover = None;
        self.duration_ms = None;
        self.set_position(0);
        let _ = self.host.playback_state(PlaybackState::Stopped);
        let _ = self.host.release();
    }

    fn position(&self) -> u64 {
        let elapsed = if self.writer.is_some() { self.position_at.elapsed() } else { Duration::ZERO };
        let position = self.position_ms + u64::try_from(elapsed.as_millis()).unwrap_or(0);
        self.duration_ms.map_or(position, |d| position.min(d))
    }

    fn set_position(&mut self, position_ms: u64) {
        self.position_ms = position_ms;
        self.position_at = Instant::now();
    }

    fn report_position(&mut self) {
        self.reported = Instant::now();
        let _ = self.host.position(self.position(), self.duration_ms);
    }

    fn report_track(&self) {
        if let Some(track) = &self.track {
            let _ = self.host.now_playing(track.clone(), self.cover.clone());
        }
    }
}

fn send_commands(queue: &Receiver<(Arc<dyn RemoteControl>, RemoteCommand)>) {
    let mut pending = None;
    while let Some((remote, command)) = pending.take().or_else(|| queue.recv().ok()) {
        // Only the last of a run of volume changes counts.
        if matches!(command, RemoteCommand::SetVolume(_)) {
            pending = queue.try_recv().ok();
            if matches!(pending, Some((_, RemoteCommand::SetVolume(_)))) {
                continue;
            }
        }
        match remote.send_command(command.clone()) {
            Ok(()) => log::info!("sent {command:?} to the device"),
            Err(e) => log::warn!("{command:?} did not reach the device: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_metadata_gets_a_title() {
        let blank = TrackMetadata {
            title: Some(String::new()),
            artist: Some(" ".into()),
            ..TrackMetadata::default()
        };
        let track = track(&blank);
        assert_eq!((track.title.as_deref(), track.artist), (Some("AirPlay"), None));
    }

    #[test]
    fn volume_and_progress_convert() {
        assert_eq!([0.0, -15.0, -30.0, -144.0].map(volume_percent), [100, 50, 0, 0]);
        assert_eq!(progress(1000, 1000 + 44_100, 1000 + 441_000), (1000, 10_000));
        // RTP time wraps, and the position may lie before the start.
        assert_eq!(progress(u32::MAX - 44_099, 44_100, 88_200), (2000, 3000));
        assert_eq!(progress(1000, 900, 45_100), (0, 1000));
    }
}
