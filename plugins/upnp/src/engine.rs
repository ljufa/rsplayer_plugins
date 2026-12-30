//! Playback: one thread takes commands (from control apps and from
//! RSPlayer) and moves decoded audio to RSPlayer.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::time::{Duration, Instant};

use rsplayer_plugin_sdk::{ControlAction, ControlParams, Host, PlaybackState, Track};

use crate::decode::{Block, Item, TrackStream};
use crate::didl;
use crate::output::{Output, Sent};
use crate::state::{Media, Shared, Transport};

/// Open the next track this long before the current one ends (gapless).
const PRELOAD_MS: u64 = 20_000;
/// After Stop or the last track, the player goes back to local playback
/// this much later: control apps stop between tracks.
const RELEASE_AFTER: Duration = Duration::from_secs(10);
/// No audio for this long while playing: the stream is dead.
const STALLED_AFTER: Duration = Duration::from_secs(30);
/// Wait before trying a full output again.
const FULL_WAIT: Duration = Duration::from_millis(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    TransitionNotAvailable,
    IllegalSeekTarget,
    Unresponsive,
}

pub enum Command {
    SetMedia(Media),
    SetNext(Option<Media>),
    Play,
    Pause,
    Stop,
    Seek(u64),
    Next,
    Previous,
    Volume(u8),
    Mute(bool),
    Host(ControlParams),
    Shutdown,
}

type Request = (Command, Option<SyncSender<Result<(), Failure>>>);

/// Sends commands to the engine.
#[derive(Clone)]
pub struct Remote(Sender<Request>);

impl Remote {
    /// Runs a command and waits until it took effect, so a control app that
    /// asks for the state right after its action sees the result.
    pub fn call(&self, command: Command) -> Result<(), Failure> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.0.send((command, Some(tx))).map_err(|_| Failure::Unresponsive)?;
        rx.recv_timeout(Duration::from_secs(5)).unwrap_or(Err(Failure::Unresponsive))
    }

    pub fn send(&self, command: Command) {
        let _ = self.0.send((command, None));
    }
}

pub fn channel() -> (Remote, Receiver<Request>) {
    let (tx, rx) = mpsc::channel();
    (Remote(tx), rx)
}

pub struct Engine {
    host: Host,
    shared: Arc<Shared>,
    current: Option<TrackStream>,
    next: Option<TrackStream>,
    output: Option<Output>,
    /// The next block, while the output is full.
    pending: Option<Block>,
    in_charge: bool,
    release_at: Option<Instant>,
    last_audio: Instant,
    last_report: Option<Instant>,
}

impl Engine {
    pub fn new(host: Host, shared: Arc<Shared>) -> Self {
        Self {
            host,
            shared,
            current: None,
            next: None,
            output: None,
            pending: None,
            in_charge: false,
            release_at: None,
            last_audio: Instant::now(),
            last_report: None,
        }
    }

    pub fn run(mut self, requests: &Receiver<Request>) {
        loop {
            let request = if self.transport().is_active() {
                requests.try_recv().map_err(|e| e == mpsc::TryRecvError::Disconnected)
            } else {
                let wait = self
                    .release_at
                    .map_or(Duration::from_secs(3600), |at| at.saturating_duration_since(Instant::now()));
                requests.recv_timeout(wait).map_err(|e| e == RecvTimeoutError::Disconnected)
            };
            match request {
                Ok((Command::Shutdown, _)) | Err(true) => break,
                Ok((command, reply)) => {
                    let result = self.handle(command);
                    if let Some(reply) = reply {
                        let _ = reply.send(result);
                    }
                }
                Err(false) => {
                    if self.transport().is_active() {
                        self.pump();
                    } else {
                        self.release_if_due();
                    }
                }
            }
        }
        self.close_output();
        if self.in_charge {
            let _ = self.host.release();
        }
    }

    fn transport(&self) -> Transport {
        self.shared.lock().transport
    }

    fn position_ms(&self) -> u64 {
        self.shared.lock().position_ms
    }

    fn handle(&mut self, command: Command) -> Result<(), Failure> {
        match command {
            Command::SetMedia(media) => self.set_media(media),
            Command::SetNext(media) => {
                self.next = None;
                self.shared.update(|s| s.next = media);
            }
            Command::Play => self.play()?,
            Command::Pause => self.pause()?,
            Command::Stop => self.stop(),
            Command::Seek(ms) => self.seek(ms)?,
            Command::Next => self.skip()?,
            Command::Previous => self.seek(0)?,
            Command::Volume(percent) => {
                self.shared.update(|s| s.volume = percent);
                let _ = self.host.volume(percent);
            }
            Command::Mute(mute) => self.shared.update(|s| s.mute = mute),
            Command::Host(control) => {
                if let Err(e) = self.host_control(&control) {
                    log::debug!("{:?} ignored: {e:?}", control.action);
                }
            }
            Command::Shutdown => {}
        }
        Ok(())
    }

    fn host_control(&mut self, control: &ControlParams) -> Result<(), Failure> {
        match control.action {
            ControlAction::Play => self.play(),
            ControlAction::Pause => self.pause(),
            ControlAction::Next => self.skip(),
            ControlAction::Prev => self.seek(0),
            ControlAction::Seek => self.seek(control.position_ms.unwrap_or(0)),
            ControlAction::Volume => {
                if let Some(percent) = control.volume_percent {
                    self.shared.update(|s| {
                        // Turning the volume in RSPlayer ends a mute, which
                        // only the control app shows.
                        if percent != s.volume {
                            s.mute = false;
                        }
                        s.volume = percent;
                    });
                }
                Ok(())
            }
            ControlAction::Yield => {
                self.close_output();
                self.in_charge = false;
                self.release_at = None;
                if self.transport().is_active() {
                    self.shared.update(|s| s.transport = Transport::Paused);
                    let _ = self.host.playback_state(PlaybackState::Paused);
                }
                Ok(())
            }
            ControlAction::Unknown => Ok(()),
        }
    }

    fn set_media(&mut self, media: Media) {
        let was_active = self.transport().is_active();
        self.current = None;
        self.next = None;
        let track = didl::parse(&media.metadata, &media.uri);
        let empty = media.uri.is_empty();
        self.shared.update(|s| {
            s.failed = false;
            s.duration_ms = track.duration_ms;
            s.track = if empty { didl::TrackInfo::default() } else { track };
            s.media = media;
            s.next = None;
            s.position_ms = 0;
            s.transport = if empty { Transport::NoMedia } else { Transport::Stopped };
        });
        // A new track set while playing plays right away.
        if was_active && !empty {
            self.start(0);
        } else {
            self.end_session();
        }
    }

    fn play(&mut self) -> Result<(), Failure> {
        match self.transport() {
            Transport::NoMedia => return Err(Failure::TransitionNotAvailable),
            Transport::Playing | Transport::Transitioning => {}
            Transport::Paused if self.current.is_some() => {
                self.last_audio = Instant::now();
                self.release_at = None;
                self.shared.update(|s| s.transport = Transport::Transitioning);
                let _ = self.host.playback_state(PlaybackState::Playing);
            }
            Transport::Paused => self.start(self.position_ms()),
            Transport::Stopped => self.start(0),
        }
        Ok(())
    }

    /// Opens the current track and plays it from `ms`.
    fn start(&mut self, ms: u64) {
        self.release_at = None;
        self.open(ms);
        if self.current.is_none() {
            return;
        }
        self.shared.update(|s| {
            s.failed = false;
            s.transport = Transport::Transitioning;
        });
        self.announce();
        let _ = self.host.playback_state(PlaybackState::Playing);
    }

    fn open(&mut self, ms: u64) {
        self.pending = None;
        let uri = self.shared.lock().media.uri.clone();
        self.last_audio = Instant::now();
        self.shared.lock().position_ms = ms;
        match TrackStream::open(&uri, ms) {
            Ok(stream) => self.current = Some(stream),
            Err(e) => self.fail(&e.to_string()),
        }
    }

    fn pause(&mut self) -> Result<(), Failure> {
        match self.transport() {
            Transport::Playing | Transport::Transitioning => {
                // Ends the audio stream: RSPlayer frees the output.
                self.close_output();
                self.shared.update(|s| s.transport = Transport::Paused);
                let _ = self.host.playback_state(PlaybackState::Paused);
                self.report_position();
                Ok(())
            }
            Transport::Paused => Ok(()),
            Transport::NoMedia | Transport::Stopped => Err(Failure::TransitionNotAvailable),
        }
    }

    fn stop(&mut self) {
        self.current = None;
        self.next = None;
        self.shared.update(|s| {
            s.position_ms = 0;
            if s.transport != Transport::NoMedia {
                s.transport = Transport::Stopped;
            }
        });
        self.end_session();
    }

    fn close_output(&mut self) {
        if let Some(output) = self.output.take() {
            output.cancel();
        }
    }

    fn end_session(&mut self) {
        self.pending = None;
        self.close_output();
        if self.in_charge {
            let _ = self.host.playback_state(PlaybackState::Stopped);
            self.release_at = Some(Instant::now() + RELEASE_AFTER);
        }
    }

    fn release_if_due(&mut self) {
        if self.release_at.is_some_and(|at| at <= Instant::now()) {
            self.release_at = None;
            self.in_charge = false;
            let _ = self.host.release();
        }
    }

    fn seek(&mut self, ms: u64) -> Result<(), Failure> {
        let (transport, duration) = {
            let s = self.shared.lock();
            (s.transport, s.duration_ms)
        };
        if !matches!(transport, Transport::Playing | Transport::Transitioning | Transport::Paused) {
            return Err(Failure::TransitionNotAvailable);
        }
        if duration.is_some_and(|d| ms > d) {
            return Err(Failure::IllegalSeekTarget);
        }
        self.open(ms);
        if transport.is_active() && self.current.is_some() {
            self.shared.update(|s| s.transport = Transport::Transitioning);
        }
        self.report_position();
        Ok(())
    }

    /// Next. Without a next track the current one just ends, on which apps
    /// that keep the playlist themselves send the following one.
    fn skip(&mut self) -> Result<(), Failure> {
        if !matches!(self.transport(), Transport::Playing | Transport::Transitioning | Transport::Paused) {
            return Err(Failure::TransitionNotAvailable);
        }
        if !self.advance() {
            self.stop();
        }
        Ok(())
    }

    /// Goes to the next track if there is one.
    fn advance(&mut self) -> bool {
        self.pending = None;
        let Some(media) = self.shared.lock().next.clone() else {
            return false;
        };
        let track = didl::parse(&media.metadata, &media.uri);
        self.shared.update(|s| {
            s.duration_ms = track.duration_ms;
            s.track = track;
            s.media = media;
            s.next = None;
            s.position_ms = 0;
        });
        match self.next.take() {
            Some(stream) => {
                self.current = Some(stream);
                self.last_audio = Instant::now();
                self.shared.update(|s| s.transport = Transport::Transitioning);
                self.announce();
                let _ = self.host.playback_state(PlaybackState::Playing);
            }
            None => self.start(0),
        }
        true
    }

    /// Moves one block of audio.
    fn pump(&mut self) {
        if self.transport() == Transport::Transitioning && self.output.as_ref().is_some_and(Output::started) {
            self.shared.update(|s| s.transport = Transport::Playing);
        }
        if let Some(block) = self.pending.take() {
            self.write(block);
            return;
        }
        let Some(stream) = &self.current else {
            self.fail("nothing to play");
            return;
        };
        match stream.items.recv_timeout(Duration::from_millis(30)) {
            Ok(Item::Block(mut block)) => {
                if self.shared.lock().mute {
                    block.samples.fill(0.0);
                }
                self.write(block);
            }
            Ok(Item::Duration(ms)) => {
                // The file knows better than the app's metadata.
                self.shared.update(|s| s.duration_ms = Some(ms));
                self.report_position();
            }
            Ok(Item::End) => {
                if !self.advance() {
                    self.finish_output();
                    self.stop();
                }
            }
            Ok(Item::Error(e)) => self.fail(&e),
            Err(RecvTimeoutError::Timeout) => {
                if self.last_audio.elapsed() > STALLED_AFTER {
                    self.fail("the server stopped sending");
                }
            }
            Err(RecvTimeoutError::Disconnected) => self.fail("the decoder stopped"),
        }
    }

    fn write(&mut self, block: Block) {
        self.last_audio = Instant::now();
        if self.output.as_ref().is_some_and(|o| (o.rate, o.channels) != (block.rate, block.channels)) {
            self.finish_output();
        }
        if self.output.is_none() {
            match Output::open(&self.host, block.rate, block.channels) {
                Ok(output) => {
                    self.in_charge = true;
                    self.output = Some(output);
                }
                Err(e) => return self.fail(&e.to_string()),
            }
        }
        let Some(output) = &self.output else { return };
        match output.send(block.samples) {
            Sent::Yes => {
                self.shared.lock().position_ms = block.end_ms;
                if self.last_report.is_none_or(|at| at.elapsed() >= Duration::from_secs(1)) {
                    self.report_position();
                }
                self.preload(block.end_ms);
            }
            Sent::Full(samples) => {
                self.pending = Some(Block { samples, ..block });
                std::thread::sleep(FULL_WAIT);
            }
            Sent::Closed(Some(reason)) => {
                self.in_charge = false;
                self.fail(&reason);
            }
            // RSPlayer closed the stream: a yield is on its way.
            Sent::Closed(None) => {
                self.close_output();
                self.shared.update(|s| s.transport = Transport::Paused);
                let _ = self.host.playback_state(PlaybackState::Paused);
            }
        }
    }

    fn preload(&mut self, position_ms: u64) {
        if self.next.is_some() {
            return;
        }
        let uri = {
            let s = self.shared.lock();
            match (&s.next, s.duration_ms) {
                (Some(next), Some(duration)) if position_ms + PRELOAD_MS >= duration => next.uri.clone(),
                _ => return,
            }
        };
        self.next = TrackStream::open(&uri, 0).ok();
    }

    /// Lets the output play what it has buffered, then closes it.
    fn finish_output(&mut self) {
        if let Some(output) = self.output.take() {
            output.finish();
        }
    }

    fn fail(&mut self, reason: &str) {
        let title = self.shared.lock().track.title.clone().unwrap_or_default();
        log::warn!("cannot play {title:?}: {reason}");
        self.host.error(format!("UPnP: cannot play {title}: {reason}"));
        self.current = None;
        self.next = None;
        self.shared.update(|s| {
            s.failed = true;
            s.transport = Transport::Stopped;
            s.position_ms = 0;
        });
        self.end_session();
    }

    fn announce(&mut self) {
        let (media, info, duration_ms) = {
            let s = self.shared.lock();
            (s.media.clone(), s.track.clone(), s.duration_ms)
        };
        log::info!("playing {:?}", info.title);
        let track = Track {
            // The query may hold a streaming service's access token, and
            // the uri is shown to every client of the player.
            uri: media.uri.split(['?', '#']).next().unwrap_or_default().to_string(),
            title: info.title,
            artist: info.artist,
            album: info.album,
            genre: info.genre,
            track_number: info.track_number,
            duration_ms,
            ..Track::default()
        };
        let _ = self.host.now_playing(track, info.art_url);
        self.report_position();
    }

    fn report_position(&mut self) {
        let (position, duration) = {
            let s = self.shared.lock();
            (s.position_ms, s.duration_ms)
        };
        self.last_report = Some(Instant::now());
        let _ = self.host.position(position, duration);
    }
}
