//! A receiver that plays test tones, as if a phone app streamed to
//! `RSPlayer`: for trying receiver support (and as an example of a receiver)
//! without an online service.
//!
//! "Tracks" are 30 s sine tones, 440 Hz, 550 Hz, 660 Hz, ... It starts
//! playing a few seconds after RSPlayer starts it (setting
//! `autoplay_after_secs`) and follows RSPlayer's play, pause, next,
//! previous and seek. When RSPlayer takes the output back (yield), it
//! pauses and stays out of the way until RSPlayer restarts.
//!
//! The `clock` setting picks how the audio is timed: `paced` writes as fast
//! as RSPlayer takes it (like librespot), `realtime` sends on its own clock
//! (like a network sender), exercising RSPlayer's drift correction.

use std::f32::consts::TAU;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use rsplayer_plugin_sdk::{
    AudioWriter, Clock, ControlAction, ControlParams, Host, InitializeParams, PlaybackState, Plugin, SampleFormat, Track,
};

const RATE: u32 = 44_100;
const CHANNELS: u16 = 2;
/// Frames per write: 10 ms.
const FRAMES: u32 = 441;
const TRACK_SECS: u64 = 30;
const FIRST_HZ: u32 = 440;
const STEP_HZ: u32 = 110;
const TRACKS: u32 = 8;

#[derive(Default)]
struct TestTone {
    commands: Option<Sender<ControlParams>>,
}

struct Config {
    autoplay_after: Option<Duration>,
    level: f32,
    clock: Clock,
}

impl Config {
    fn from(init: &InitializeParams) -> Self {
        let setting = |key: &str, default: u64| init.settings.get(key).and_then(serde_json::Value::as_u64).unwrap_or(default);
        let secs = setting("autoplay_after_secs", 5);
        let clock = match init.settings.get("clock").and_then(serde_json::Value::as_str) {
            Some("realtime") => Clock::Realtime,
            _ => Clock::Paced,
        };
        #[allow(clippy::cast_precision_loss)]
        let level = setting("level", 10).min(100) as f32 / 100.0;
        Self {
            autoplay_after: (secs > 0).then(|| Duration::from_secs(secs)),
            level,
            clock,
        }
    }
}

impl Plugin for TestTone {
    fn initialize(&mut self, init: &InitializeParams, host: &Host) -> Result<(), String> {
        if init.audio.is_none() {
            return Err("RSPlayer gave no audio endpoint (is `receiver` in the manifest's capabilities?)".into());
        }
        let config = Config::from(init);
        let (tx, rx) = mpsc::channel();
        self.commands = Some(tx);
        let host = host.clone();
        std::thread::Builder::new()
            .name("tone".into())
            .spawn(move || Player::new(host, config).run(&rx))
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn on_control(&mut self, control: ControlParams, _host: &Host) {
        if let Some(tx) = &self.commands {
            let _ = tx.send(control);
        }
    }

    fn shutdown(&mut self) {
        // Ends the player thread's loop.
        self.commands = None;
    }
}

struct Player {
    host: Host,
    config: Config,
    track: u32,
    /// Frames played in the current track.
    frame: u64,
    playing: bool,
    writer: Option<AudioWriter>,
    /// Realtime: when the next packet is due.
    next_due: Instant,
    last_position_report: Instant,
}

impl Player {
    fn new(host: Host, config: Config) -> Self {
        Self {
            host,
            config,
            track: 0,
            frame: 0,
            playing: false,
            writer: None,
            next_due: Instant::now(),
            last_position_report: Instant::now(),
        }
    }

    fn run(mut self, commands: &Receiver<ControlParams>) {
        if let Some(delay) = self.config.autoplay_after {
            match commands.recv_timeout(delay) {
                Err(RecvTimeoutError::Disconnected) => return,
                Ok(control) => self.handle(&control),
                Err(RecvTimeoutError::Timeout) => {}
            }
            eprintln!("starting playback ({:?} clock)", self.config.clock);
            self.announce();
            self.set_playing(true);
        }
        loop {
            // Paused: wait for a command. Playing: take the ones that came.
            let next = if self.playing {
                match commands.try_recv() {
                    Ok(control) => Some(control),
                    Err(mpsc::TryRecvError::Empty) => None,
                    Err(mpsc::TryRecvError::Disconnected) => break,
                }
            } else {
                match commands.recv() {
                    Ok(control) => Some(control),
                    Err(_) => break,
                }
            };
            if let Some(control) = next {
                self.handle(&control);
                continue;
            }
            self.play_packet();
        }
        let _ = self.host.release();
    }

    fn handle(&mut self, control: &ControlParams) {
        match control.action {
            ControlAction::Play => self.set_playing(true),
            ControlAction::Pause => self.set_playing(false),
            ControlAction::Next => self.change_track(self.track + 1),
            ControlAction::Prev => {
                // Like most players: back to the start unless near it.
                if self.frame > u64::from(RATE) * 3 {
                    self.frame = 0;
                    self.report_position();
                } else {
                    self.change_track(self.track + TRACKS - 1);
                }
            }
            ControlAction::Seek => {
                let ms = control.position_ms.unwrap_or(0).min(TRACK_SECS * 1000);
                self.frame = ms * u64::from(RATE) / 1000;
                self.report_position();
            }
            // A real receiver shows this on its remote side (the phone's
            // slider); the player applies the volume itself.
            ControlAction::Volume => {
                if let Some(percent) = control.volume_percent {
                    eprintln!("RSPlayer volume is {percent}%");
                }
            }
            ControlAction::Yield => {
                eprintln!("RSPlayer took the output back, pausing");
                self.writer = None;
                self.playing = false;
                let _ = self.host.playback_state(PlaybackState::Paused);
            }
            ControlAction::Unknown => {}
        }
    }

    fn hz(&self) -> u32 {
        FIRST_HZ + STEP_HZ * (self.track % TRACKS)
    }

    fn announce(&self) {
        let hz = self.hz();
        let track = Track {
            uri: format!("tone:{hz}"),
            title: Some(format!("{hz} Hz")),
            artist: Some("Test tone".into()),
            album: Some("RSPlayer receiver test".into()),
            track_number: Some((self.track % TRACKS + 1).to_string()),
            duration_ms: Some(TRACK_SECS * 1000),
            ..Track::default()
        };
        let _ = self.host.now_playing(track, None);
        self.report_position();
    }

    fn report_position(&self) {
        let _ = self.host.position(self.frame * 1000 / u64::from(RATE), Some(TRACK_SECS * 1000));
    }

    fn change_track(&mut self, track: u32) {
        self.track = track % TRACKS;
        self.frame = 0;
        self.announce();
    }

    fn set_playing(&mut self, playing: bool) {
        self.playing = playing;
        if playing {
            self.next_due = Instant::now();
            let _ = self.host.playback_state(PlaybackState::Playing);
        } else {
            // Ends the stream: RSPlayer frees the output while paused.
            self.writer = None;
            let _ = self.host.playback_state(PlaybackState::Paused);
        }
    }

    fn play_packet(&mut self) {
        if self.writer.is_none() {
            match self.host.open_audio(RATE, CHANNELS, SampleFormat::F32le, self.config.clock) {
                Ok(writer) => self.writer = Some(writer),
                Err(e) => {
                    self.host.error(format!("cannot play: {e}"));
                    self.set_playing(false);
                    return;
                }
            }
        }
        let samples = self.packet();
        if self.config.clock == Clock::Realtime {
            // Our own clock: one packet every 10 ms.
            let now = Instant::now();
            if self.next_due > now {
                std::thread::sleep(self.next_due - now);
            }
            self.next_due += Duration::from_millis(10);
        }
        let written = self.writer.as_mut().map(|w| w.write_f32(&samples));
        if let Some(Err(e)) = written {
            // RSPlayer closed the stream: a yield is on its way.
            eprintln!("stream closed: {e}");
            self.writer = None;
            self.playing = false;
            return;
        }
        self.frame += u64::from(FRAMES);
        if self.last_position_report.elapsed() >= Duration::from_secs(1) {
            self.last_position_report = Instant::now();
            self.report_position();
        }
        if self.frame >= TRACK_SECS * u64::from(RATE) {
            self.change_track(self.track + 1);
        }
    }

    /// The next 10 ms, stereo interleaved.
    fn packet(&self) -> Vec<f32> {
        #[allow(clippy::cast_precision_loss)]
        let step = TAU * self.hz() as f32 / RATE as f32;
        (0..u64::from(FRAMES))
            .flat_map(|i| {
                // Phase from the frame number (mod one second) keeps the
                // tone continuous across packets and seeks.
                #[allow(clippy::cast_precision_loss)]
                let n = ((self.frame + i) % u64::from(RATE)) as f32;
                let v = (step * n).sin() * self.config.level;
                [v, v]
            })
            .collect()
    }
}

fn main() -> std::io::Result<()> {
    rsplayer_plugin_sdk::run(TestTone::default())
}
