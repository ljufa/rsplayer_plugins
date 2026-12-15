//! librespot wiring: discovery and login, the Connect device (`Spirc`),
//! and the adapters that turn librespot's sink, mixer and events into
//! RSPlayer's receiver protocol.

use std::future::Future;
use std::hash::{BuildHasher, Hasher};
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use librespot::connect::{ConnectConfig, Spirc};
use librespot::core::cache::Cache;
use librespot::core::config::{DeviceType, SessionConfig};
use librespot::core::session::Session;
use librespot::core::Error;
use librespot::discovery::Discovery;
use librespot::metadata::audio::{AudioItem, UniqueFields};
use librespot::playback::audio_backend::{Sink, SinkError, SinkResult};
use librespot::playback::config::{Bitrate, PlayerConfig};
use librespot::playback::convert::Converter;
use librespot::playback::decoder::AudioPacket;
use librespot::playback::mixer::{Mixer, MixerConfig};
use librespot::playback::player::{Player, PlayerEvent, PlayerEventChannel};
use log::{debug, info, warn};
use rsplayer_plugin_sdk::{AudioWriter, Clock, ControlAction, ControlParams, Host, PlaybackState, SampleFormat, Track};
use tokio::sync::mpsc;

/// librespot always decodes to this.
const RATE: u32 = 44_100;
const CHANNELS: u16 = 2;

/// Reconnecting after the Connect device stopped: at most this many times
/// in [`RECONNECT_WINDOW`], then it waits for a new login from an app.
const RECONNECT_LIMIT: usize = 5;
const RECONNECT_WINDOW: Duration = Duration::from_secs(600);

pub enum Command {
    Control(ControlParams),
    Shutdown,
}

pub struct Config {
    pub device_name: String,
    /// 96, 160 or 320 kbit/s.
    pub bitrate: u32,
    pub normalisation: bool,
    pub data_dir: PathBuf,
    /// The address to announce; None picks the default route's.
    pub address: Option<IpAddr>,
    /// TCP port of the login endpoint the apps connect to; 0 picks one.
    pub port: u16,
}

/// The local address of the default route: the LAN address apps can
/// reach, where announcing every interface would include unreachable ones
/// (Docker bridges, VPNs). Connecting a UDP socket sends nothing.
fn default_route_address() -> Option<IpAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    // TEST-NET-1 (RFC 5737): routed by the default route, never reached.
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    let address = socket.local_addr().ok()?.ip();
    (!address.is_unspecified() && !address.is_loopback()).then_some(address)
}

/// A device id that stays the same across restarts, so the Spotify apps
/// see one device. Random, kept in the data directory.
fn device_id(data_dir: &Path) -> String {
    let path = data_dir.join("device_id");
    if let Ok(id) = std::fs::read_to_string(&path) {
        let id = id.trim();
        if id.len() == 40 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return id.to_string();
        }
    }
    let random = || std::collections::hash_map::RandomState::new().build_hasher().finish();
    let id = format!("{:016x}{:016x}{:08x}", random(), random(), random() & 0xffff_ffff);
    if let Err(e) = std::fs::write(&path, &id) {
        warn!("Cannot save the device id: {e}");
    }
    id
}

#[allow(clippy::too_many_lines, reason = "one select loop over the device's whole life")]
pub async fn run(config: Config, host: Host, mut commands: mpsc::UnboundedReceiver<Command>) {
    let device_id = device_id(&config.data_dir);
    let session_config = SessionConfig {
        device_id: device_id.clone(),
        ..SessionConfig::default()
    };
    // Credentials only: RSPlayer owns the volume, and audio files are not
    // kept.
    let cache = Cache::new(Some(config.data_dir.as_path()), None, None, None)
        .inspect_err(|e| warn!("Cannot use the credentials cache: {e}"))
        .ok();
    let mut credentials = cache.as_ref().and_then(Cache::credentials);

    let address = config.address.or_else(default_route_address);
    let mut builder = Discovery::builder(device_id.as_str(), session_config.client_id.as_str())
        .name(config.device_name.clone())
        .device_type(DeviceType::Speaker)
        .port(config.port);
    if let Some(address) = address {
        builder = builder.zeroconf_ip(vec![address]);
    }
    let mut discovery = match builder.launch() {
        Ok(d) => {
            let on = address.map_or_else(|| "all addresses".to_string(), |a| a.to_string());
            info!("Announcing \"{}\" as a Spotify Connect device on {on}", config.device_name);
            Some(d)
        }
        Err(e) => {
            warn!("Spotify Connect discovery failed: {e}");
            None
        }
    };
    if discovery.is_none() && credentials.is_none() {
        host.error("Spotify: the device cannot be announced on the network, and there is no saved login");
    }

    let mixer: Arc<dyn Mixer> = Arc::new(RsMixer::new(host.clone()));
    let player_config = PlayerConfig {
        bitrate: match config.bitrate {
            96 => Bitrate::Bitrate96,
            160 => Bitrate::Bitrate160,
            _ => Bitrate::Bitrate320,
        },
        normalisation: config.normalisation,
        position_update_interval: Some(Duration::from_secs(1)),
        ..PlayerConfig::default()
    };
    let mut session = Session::new(session_config.clone(), cache.clone());
    let sink_host = host.clone();
    let player = Player::new(player_config, session.clone(), mixer.get_soft_volume(), move || {
        Box::new(RsSink::new(sink_host.clone())) as Box<dyn Sink>
    });
    tokio::spawn(report_events(player.get_player_event_channel(), host.clone()));

    let mut spirc: Option<Spirc> = None;
    let mut spirc_task: Option<Pin<Box<dyn Future<Output = ()> + Send>>> = None;
    let mut connecting = credentials.is_some();
    let mut reconnects: Vec<Instant> = Vec::new();

    loop {
        tokio::select! {
            login = async { discovery.as_mut().expect("guarded").next().await }, if discovery.is_some() => {
                let Some(login) = login else {
                    warn!("Spotify Connect discovery stopped");
                    discovery = None;
                    continue;
                };
                info!("Logged in from a Spotify app");
                credentials = Some(login);
                reconnects.clear();
                stop_spirc(&mut spirc, &mut spirc_task);
                if !session.is_invalid() {
                    session.shutdown();
                }
                connecting = true;
            }
            () = async {}, if connecting => {
                connecting = false;
                if session.is_invalid() {
                    session = Session::new(session_config.clone(), cache.clone());
                    player.set_session(session.clone());
                }
                let connect_config = ConnectConfig {
                    name: config.device_name.clone(),
                    device_type: DeviceType::Speaker,
                    ..ConnectConfig::default()
                };
                let login = credentials.clone().unwrap_or_default();
                match Spirc::new(connect_config, session.clone(), login, player.clone(), mixer.clone()).await {
                    Ok((s, task)) => {
                        info!("Spotify Connect device ready");
                        spirc = Some(s);
                        spirc_task = Some(Box::pin(task));
                    }
                    Err(e) => {
                        warn!("Spotify Connect failed: {e}");
                        host.error(format!("Spotify: cannot connect: {e}"));
                        if retry_allowed(&mut reconnects) {
                            tokio::time::sleep(Duration::from_secs(10)).await;
                            connecting = true;
                        }
                    }
                }
            }
            () = async { spirc_task.as_mut().expect("guarded").await }, if spirc_task.is_some() => {
                spirc_task = None;
                spirc = None;
                warn!("Spotify Connect stopped");
                let _ = host.release();
                if credentials.is_some() && retry_allowed(&mut reconnects) {
                    if !session.is_invalid() {
                        session.shutdown();
                    }
                    connecting = true;
                } else {
                    host.error("Spotify: the connection keeps dropping; log in again from a Spotify app");
                }
            }
            command = commands.recv() => match command {
                Some(Command::Control(control)) => {
                    if let Some(spirc) = &spirc
                        && let Err(e) = apply(spirc, &control)
                    {
                        debug!("Spotify: {:?} failed: {e}", control.action);
                    }
                }
                Some(Command::Shutdown) | None => break,
            },
        }
    }

    info!("Shutting down");
    let _ = host.release();
    stop_spirc(&mut spirc, &mut spirc_task);
    if let Some(discovery) = discovery {
        let _ = tokio::time::timeout(Duration::from_secs(1), discovery.shutdown()).await;
    }
}

fn retry_allowed(reconnects: &mut Vec<Instant>) -> bool {
    reconnects.retain(|t| t.elapsed() < RECONNECT_WINDOW);
    reconnects.push(Instant::now());
    reconnects.len() <= RECONNECT_LIMIT
}

/// Stops the Connect device; its task finishes on its own.
fn stop_spirc(spirc: &mut Option<Spirc>, task: &mut Option<Pin<Box<dyn Future<Output = ()> + Send>>>) {
    if let Some(spirc) = spirc.take()
        && let Err(e) = spirc.shutdown()
    {
        debug!("Spotify Connect shutdown: {e}");
    }
    if let Some(task) = task.take() {
        tokio::spawn(task);
    }
}

fn apply(spirc: &Spirc, control: &ControlParams) -> Result<(), Error> {
    match control.action {
        ControlAction::Play => spirc.play(),
        // After a yield RSPlayer plays something else: pause, so the apps
        // show it, and resuming there takes the output back.
        ControlAction::Pause | ControlAction::Yield => spirc.pause(),
        ControlAction::Next => spirc.next(),
        ControlAction::Prev => spirc.prev(),
        ControlAction::Seek => {
            let ms = control.position_ms.unwrap_or(0);
            spirc.set_position_ms(u32::try_from(ms).unwrap_or(u32::MAX))
        }
        ControlAction::Volume => match control.volume_percent {
            Some(percent) => spirc.set_volume(percent_to_volume(percent)),
            None => Ok(()),
        },
        ControlAction::Unknown => Ok(()),
    }
}

/// Spotify's volume is 0 to 65535, linear in its slider.
fn percent_to_volume(percent: u8) -> u16 {
    u16::try_from(u32::from(percent.min(100)) * u32::from(u16::MAX) / 100).unwrap_or(u16::MAX)
}

fn volume_to_percent(volume: u16) -> u8 {
    u8::try_from((u32::from(volume) * 100 + u32::from(u16::MAX) / 2) / u32::from(u16::MAX)).unwrap_or(100)
}

/// Writes librespot's PCM to RSPlayer. A stream per play: `start` opens
/// it (taking charge of RSPlayer's output), `stop` (pause, end) closes it.
/// A refused or closed stream is a sink error, on which librespot pauses.
struct RsSink {
    host: Host,
    writer: Option<AudioWriter>,
    converter: Option<Converter>,
}

impl RsSink {
    fn new(host: Host) -> Self {
        Self {
            host,
            writer: None,
            converter: None,
        }
    }
}

impl Sink for RsSink {
    fn start(&mut self) -> SinkResult<()> {
        if self.writer.is_none() {
            let writer = self
                .host
                .open_audio(RATE, CHANNELS, SampleFormat::F32le, Clock::Paced)
                .map_err(|e| SinkError::ConnectionRefused(e.to_string()))?;
            self.writer = Some(writer);
        }
        Ok(())
    }

    fn stop(&mut self) -> SinkResult<()> {
        // Never an error: librespot exits on a failed stop.
        self.writer = None;
        Ok(())
    }

    fn write(&mut self, packet: AudioPacket, _converter: &mut Converter) -> SinkResult<()> {
        let AudioPacket::Samples(samples) = packet else {
            return Err(SinkError::InvalidParams("passthrough audio is not supported".into()));
        };
        let Some(writer) = self.writer.as_mut() else {
            return Err(SinkError::NotConnected("no stream".into()));
        };
        // Plain conversion, no dither: f32 keeps far more than 16 bits.
        let converter = self.converter.get_or_insert_with(|| Converter::new(None));
        let samples = converter.f64_to_f32(&samples);
        writer.write_f32(&samples).map_err(|e| {
            // RSPlayer took the output back.
            self.writer = None;
            SinkError::OnWrite(e.to_string())
        })
    }
}

/// Spotify's volume control. It does not touch the audio: RSPlayer applies
/// its own volume, and this keeps the two in step.
struct RsMixer {
    host: Host,
    volume: AtomicU16,
}

impl RsMixer {
    fn new(host: Host) -> Self {
        Self {
            host,
            volume: AtomicU16::new(u16::MAX / 2),
        }
    }
}

impl Mixer for RsMixer {
    fn open(_: MixerConfig) -> Result<Self, Error> {
        Err(Error::unimplemented("RsMixer is built with RsMixer::new"))
    }

    fn volume(&self) -> u16 {
        self.volume.load(Ordering::Relaxed)
    }

    /// Called for a change from a Spotify app and for one from RSPlayer
    /// (which ignores the echo).
    fn set_volume(&self, volume: u16) {
        self.volume.store(volume, Ordering::Relaxed);
        let _ = self.host.volume(volume_to_percent(volume));
    }
}

fn track(item: &AudioItem) -> Track {
    let mut track = Track {
        uri: item.uri.clone(),
        title: Some(item.name.clone()),
        duration_ms: Some(u64::from(item.duration_ms)),
        ..Track::default()
    };
    match &item.unique_fields {
        UniqueFields::Track {
            artists,
            album,
            album_artists,
            number,
            disc_number,
            ..
        } => {
            let names: Vec<&str> = artists.iter().map(|a| a.name.as_str()).collect();
            track.artist = Some(names.join(", "));
            track.album = Some(album.clone());
            track.album_artist = (!album_artists.is_empty()).then(|| album_artists.join(", "));
            track.track_number = Some(number.to_string());
            track.disc_number = Some(disc_number.to_string());
        }
        UniqueFields::Local {
            artists,
            album,
            album_artists,
            number,
            disc_number,
            ..
        } => {
            track.artist.clone_from(artists);
            track.album.clone_from(album);
            track.album_artist.clone_from(album_artists);
            track.track_number = number.map(|n| n.to_string());
            track.disc_number = disc_number.map(|n| n.to_string());
        }
        UniqueFields::Episode { show_name, .. } => {
            track.artist = Some(show_name.clone());
            track.album = Some(show_name.clone());
        }
    }
    track
}

/// The largest cover.
fn cover(item: &AudioItem) -> Option<String> {
    item.covers.iter().max_by_key(|c| c.width).map(|c| c.url.clone())
}

async fn report_events(mut events: PlayerEventChannel, host: Host) {
    let mut duration_ms = None;
    while let Some(event) = events.recv().await {
        match event {
            PlayerEvent::TrackChanged { audio_item } => {
                duration_ms = Some(u64::from(audio_item.duration_ms));
                info!("Track: {}", audio_item.name);
                let _ = host.now_playing(track(&audio_item), cover(&audio_item));
            }
            PlayerEvent::Playing { position_ms, .. } => {
                let _ = host.playback_state(PlaybackState::Playing);
                let _ = host.position(u64::from(position_ms), duration_ms);
            }
            PlayerEvent::Paused { position_ms, .. } => {
                let _ = host.playback_state(PlaybackState::Paused);
                let _ = host.position(u64::from(position_ms), duration_ms);
            }
            PlayerEvent::PositionChanged { position_ms, .. }
            | PlayerEvent::Seeked { position_ms, .. }
            | PlayerEvent::PositionCorrection { position_ms, .. } => {
                let _ = host.position(u64::from(position_ms), duration_ms);
            }
            PlayerEvent::Stopped { .. } => {
                let _ = host.playback_state(PlaybackState::Stopped);
            }
            // Another device took over, or the app disconnected: RSPlayer
            // shows local playback again.
            PlayerEvent::SessionDisconnected { .. } => {
                info!("Spotify session ended");
                let _ = host.release();
            }
            PlayerEvent::SessionClientChanged { client_name, .. } => {
                debug!("Controlled from {client_name}");
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_percent_round_trips() {
        for p in 0..=100 {
            assert_eq!(volume_to_percent(percent_to_volume(p)), p);
        }
        assert_eq!(percent_to_volume(100), u16::MAX);
        assert_eq!(volume_to_percent(u16::MAX / 2), 50);
    }

    #[test]
    fn device_id_is_kept() {
        let dir = std::env::temp_dir().join(format!("rsplayer-spotify-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let id = device_id(&dir);
        assert_eq!(id.len(), 40);
        assert_eq!(device_id(&dir), id);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
