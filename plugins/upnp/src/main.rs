//! UPnP/DLNA media renderer for RSPlayer.
//!
//! RSPlayer shows up as a player in UPnP control apps on the local network.
//! The app sends the URL of a track (from a media server, or from a
//! streaming service it is logged in to); this plugin fetches and decodes
//! it and sends the audio to RSPlayer as a paced stream.
//!
//! Threads: the SDK's loop (main), the engine (playback), a decoder per
//! open track, the HTTP server with a thread per request, the event sender
//! and SSDP discovery.

mod decode;
mod didl;
mod engine;
mod events;
mod http;
mod net;
mod output;
mod source;
mod ssdp;
mod state;
mod upnp;

use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;

use rsplayer_plugin_sdk::{ControlParams, Host, InitializeParams, Plugin};

use crate::engine::{Command, Engine, Remote};

#[derive(Default)]
struct Upnp {
    engine: Option<Remote>,
    stop: Arc<AtomicBool>,
    /// Finish on shutdown: the engine releases the output, discovery says
    /// goodbye.
    threads: Vec<thread::JoinHandle<()>>,
}

struct Config {
    name: String,
    port: u16,
    address: Option<Ipv4Addr>,
}

fn config(init: &InitializeParams) -> Result<Config, String> {
    let text = |key: &str| {
        let value = init.settings.get(key).and_then(serde_json::Value::as_str).unwrap_or_default().trim();
        (!value.is_empty()).then(|| value.to_string())
    };
    Ok(Config {
        name: text("device_name").unwrap_or_else(|| "RSPlayer".into()),
        port: init
            .settings
            .get("port")
            .and_then(serde_json::Value::as_u64)
            .and_then(|p| u16::try_from(p).ok())
            .unwrap_or(49494),
        address: text("network_address")
            .map(|a| a.parse().map_err(|_| format!("network address {a:?} is not an IPv4 address")))
            .transpose()?,
    })
}

/// Control apps recognize the renderer by its id: keep it.
fn device_uuid(data_dir: &Path) -> String {
    let file = data_dir.join("device_id");
    if let Some(id) = std::fs::read_to_string(&file).ok().and_then(|t| uuid::Uuid::parse_str(t.trim()).ok()) {
        return id.to_string();
    }
    let id = uuid::Uuid::new_v4().to_string();
    if let Err(e) = std::fs::write(&file, &id) {
        log::warn!("cannot save the device id: {e}");
    }
    id
}

fn spawn(name: &str, run: impl FnOnce() + Send + 'static) -> Result<thread::JoinHandle<()>, String> {
    thread::Builder::new().name(name.into()).spawn(run).map_err(|e| e.to_string())
}

impl Plugin for Upnp {
    fn initialize(&mut self, init: &InitializeParams, host: &Host) -> Result<(), String> {
        if init.audio.is_none() {
            return Err("RSPlayer gave no audio endpoint; is this RSPlayer too old for receivers?".into());
        }
        let config = config(init)?;
        let uuid = device_uuid(Path::new(&init.data_dir));
        let listener = http::bind(config.port).map_err(|e| format!("cannot listen for control apps: {e}"))?;
        let http_port = listener.local_addr().map_err(|e| e.to_string())?.port();

        let (changed_tx, changed_rx) = mpsc::channel();
        let shared = Arc::new(state::Shared::new(changed_tx.clone()));
        let subscriptions = Arc::new(events::Subscriptions::new(changed_tx));
        let (engine, requests) = engine::channel();

        let player = Engine::new(host.clone(), shared.clone());
        self.threads.push(spawn("engine", move || player.run(&requests))?);

        let (sender, state) = (subscriptions.clone(), shared.clone());
        spawn("events", move || sender.run(&state, &changed_rx))?;

        let server = Arc::new(http::Server {
            name: config.name,
            uuid: uuid.clone(),
            actions: upnp::Actions {
                shared,
                engine: engine.clone(),
            },
            subscriptions,
        });
        spawn("http-accept", move || server.run(&listener))?;

        let discovery = ssdp::Ssdp {
            uuid,
            http_port,
            only: config.address,
        };
        let (stop, host) = (self.stop.clone(), host.clone());
        self.threads.push(spawn("ssdp", move || {
            if let Err(e) = discovery.run(&stop) {
                log::error!("discovery failed: {e}");
                host.error(format!("UPnP: control apps cannot find RSPlayer: {e}"));
            }
        })?);
        self.engine = Some(engine);
        Ok(())
    }

    fn on_control(&mut self, control: ControlParams, _host: &Host) {
        if let Some(engine) = &self.engine {
            engine.send(Command::Host(control));
        }
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(engine) = self.engine.take() {
            engine.send(Command::Shutdown);
        }
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

fn main() -> std::io::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn,rsplayer_upnp=info"))
        .format_timestamp(None)
        .init();
    // For https streams (ureq has no TLS provider of its own here).
    #[allow(deprecated, reason = "ring has no post-quantum key exchange; aws-lc is hard to cross-compile")]
    let _ = rustls::crypto::ring::default_provider().install_default();
    rsplayer_plugin_sdk::run(Upnp::default())
}
