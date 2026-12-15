//! Spotify Connect receiver for RSPlayer, built on librespot.
//!
//! RSPlayer shows up as a Spotify Connect device on the local network.
//! Picking it in a Spotify app (Premium only) logs the device in; the
//! credentials are cached in the plugin's data directory, so it stays
//! available after a restart. librespot decodes, and this plugin sends the
//! PCM to RSPlayer as a paced stream (see `spotify::RsSink`), so RSPlayer's
//! output, DSP and volume apply.
//!
//! The SDK's loop runs on the main thread. librespot runs on a tokio
//! runtime in its own thread; RSPlayer's controls reach it through a
//! channel.

mod spotify;

use std::path::PathBuf;
use std::thread;

use rsplayer_plugin_sdk::{ControlParams, Host, InitializeParams, Plugin};
use tokio::sync::mpsc;

use crate::spotify::{Command, Config};

#[derive(Default)]
struct Spotify {
    commands: Option<mpsc::UnboundedSender<Command>>,
    runtime: Option<thread::JoinHandle<()>>,
}

fn config(init: &InitializeParams) -> Config {
    let text = |key: &str| init.settings.get(key).and_then(serde_json::Value::as_str).map(str::to_string);
    let device_name = text("device_name")
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "RSPlayer".to_string());
    let bitrate = text("bitrate").and_then(|b| b.parse().ok()).unwrap_or(320);
    let normalisation = init.settings.get("normalisation").and_then(serde_json::Value::as_bool).unwrap_or(false);
    Config {
        device_name,
        bitrate,
        normalisation,
        data_dir: PathBuf::from(&init.data_dir),
        port: init
            .settings
            .get("discovery_port")
            .and_then(serde_json::Value::as_u64)
            .and_then(|p| u16::try_from(p).ok())
            .unwrap_or(43210),
        address: text("network_address").and_then(|a| {
            let a = a.trim();
            if a.is_empty() {
                return None;
            }
            a.parse()
                .inspect_err(|_| log::warn!("network_address {a:?} is not an IP address, picking one"))
                .ok()
        }),
    }
}

impl Plugin for Spotify {
    fn initialize(&mut self, init: &InitializeParams, host: &Host) -> Result<(), String> {
        if init.audio.is_none() {
            return Err("RSPlayer gave no audio endpoint; is this RSPlayer too old for receivers?".into());
        }
        let config = config(init);
        let (tx, rx) = mpsc::unbounded_channel();
        let host = host.clone();
        let runtime = thread::Builder::new()
            .name("spotify".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
                    Ok(r) => r,
                    Err(e) => {
                        host.error(format!("Spotify: cannot start: {e}"));
                        return;
                    }
                };
                runtime.block_on(spotify::run(config, host, rx));
                // librespot leaves tasks behind (the discovery server, the
                // session); do not wait for them.
                runtime.shutdown_background();
            })
            .map_err(|e| e.to_string())?;
        self.commands = Some(tx);
        self.runtime = Some(runtime);
        Ok(())
    }

    fn on_control(&mut self, control: ControlParams, _host: &Host) {
        if let Some(tx) = &self.commands {
            let _ = tx.send(Command::Control(control));
        }
    }

    fn shutdown(&mut self) {
        if let Some(tx) = self.commands.take() {
            let _ = tx.send(Command::Shutdown);
        }
        if let Some(runtime) = self.runtime.take() {
            let _ = runtime.join();
        }
    }
}

fn main() -> std::io::Result<()> {
    // librespot logs through `log`; stderr reaches RSPlayer's log.
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn,librespot=info,rsplayer_spotify=info"))
        .format_timestamp(None)
        .init();
    rsplayer_plugin_sdk::run(Spotify::default())
}
