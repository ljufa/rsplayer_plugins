//! Classic AirPlay (AirPlay 1) receiver for RSPlayer, built on `shairplay`.
//!
//! RSPlayer shows up as a speaker on Apple devices. The library does the
//! protocol and decodes; `player` smooths the audio and sends it to
//! RSPlayer as a realtime stream (the phone's clock sets the pace).
//!
//! Threads: the SDK's loop (main), tokio's for the library, the player, and
//! one for commands to the phone.

mod player;
mod smoother;

use std::hash::{BuildHasher, Hasher};
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

use rsplayer_plugin_sdk::{ControlParams, Host, InitializeParams, Plugin};
use shairplay::{Ap1Codec, Ap1Encryption, BindConfig, MdnsScope, RaopServer};

use crate::player::{Handler, Message, Player};

#[derive(Default)]
struct AirPlay {
    messages: Option<Sender<Message>>,
    player: Option<thread::JoinHandle<()>>,
    server: Option<(tokio::runtime::Runtime, RaopServer)>,
}

/// The local address of the default route, so Docker bridges and VPNs are
/// not announced. Connecting a UDP socket sends nothing.
fn default_route_address() -> Option<IpAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    let address = socket.local_addr().ok()?.ip();
    (!address.is_unspecified() && !address.is_loopback()).then_some(address)
}

/// Apple devices recognize the speaker by this MAC-like id: random, kept.
fn device_id(data_dir: &Path) -> [u8; 6] {
    let file = data_dir.join("device_id");
    if let Some(id) = std::fs::read_to_string(&file).ok().and_then(|t| parse_id(t.trim())) {
        return id;
    }
    let random = std::hash::RandomState::new().build_hasher().finish().to_le_bytes();
    let mut id = [random[0], random[1], random[2], random[3], random[4], random[5]];
    // Locally administered, unicast.
    id[0] = (id[0] & 0xfc) | 0x02;
    let text = id.map(|b| format!("{b:02x}")).join(":");
    if let Err(e) = std::fs::write(&file, text) {
        log::warn!("cannot save the device id: {e}");
    }
    id
}

fn parse_id(text: &str) -> Option<[u8; 6]> {
    let bytes: Vec<u8> = text.split(':').map(|b| u8::from_str_radix(b, 16)).collect::<Result<_, _>>().ok()?;
    bytes.try_into().ok()
}

impl Plugin for AirPlay {
    fn initialize(&mut self, init: &InitializeParams, host: &Host) -> Result<(), String> {
        if init.audio.is_none() {
            return Err("RSPlayer gave no audio endpoint; is this RSPlayer too old for receivers?".into());
        }
        let text = |key: &str| {
            let value = init.settings.get(key).and_then(serde_json::Value::as_str).unwrap_or_default().trim();
            (!value.is_empty()).then(|| value.to_string())
        };
        let name = text("device_name").unwrap_or_else(|| "RSPlayer".into());
        let port = init
            .settings
            .get("port")
            .and_then(serde_json::Value::as_u64)
            .and_then(|p| u16::try_from(p).ok())
            .unwrap_or(5000);
        let address = match text("network_address") {
            Some(a) => Some(a.parse::<IpAddr>().map_err(|_| format!("network address {a:?} is not an IP address"))?),
            None => default_route_address(),
        };

        let (tx, rx) = std::sync::mpsc::channel();
        let mut builder = RaopServer::builder()
            .name(name.clone())
            .hwaddr(device_id(Path::new(&init.data_dir)))
            .port(port)
            .advertise_codecs([Ap1Codec::Pcm, Ap1Codec::Alac])
            // iPhones hang up when RSA is missing; other senders may do without.
            .advertise_encryption([Ap1Encryption::None, Ap1Encryption::Rsa]);
        if let Some(address) = address {
            builder = builder.mdns_scope(MdnsScope::from_bind(&BindConfig::new().addrs([address])));
        }
        let mut server = builder.build(Arc::new(Handler::new(tx.clone()))).map_err(|e| e.to_string())?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        runtime.block_on(server.start()).map_err(|e| format!("cannot start AirPlay on port {port}: {e}"))?;
        log::info!(
            "Announcing \"{name}\" on {}, port {}",
            address.map_or_else(|| "all addresses".into(), |a| a.to_string()),
            // Another one when the port was taken.
            server.service_info().port
        );

        let player = Player::new(host.clone())?;
        self.player = Some(
            thread::Builder::new()
                .name("player".into())
                .spawn(move || player.run(&rx))
                .map_err(|e| e.to_string())?,
        );
        self.messages = Some(tx);
        self.server = Some((runtime, server));
        Ok(())
    }

    fn on_control(&mut self, control: ControlParams, _host: &Host) {
        if let Some(tx) = &self.messages {
            let _ = tx.send(Message::Control(control));
        }
    }

    fn shutdown(&mut self) {
        if let Some(tx) = self.messages.take() {
            let _ = tx.send(Message::Shutdown);
        }
        if let Some(player) = self.player.take() {
            let _ = player.join();
        }
        if let Some((runtime, mut server)) = self.server.take() {
            runtime.block_on(async {
                let _ = tokio::time::timeout(Duration::from_secs(1), server.stop()).await;
                // The mDNS thread still has to send the goodbye, or the
                // speaker stays in the phones' lists.
                tokio::time::sleep(Duration::from_millis(200)).await;
            });
            runtime.shutdown_background();
        }
    }
}

fn main() -> std::io::Result<()> {
    // Not RUST_LOG: the plugin inherits RSPlayer's, which leaves the library
    // out. stderr reaches RSPlayer's log; stdout is the protocol.
    let filter = std::env::var("RSPLAYER_AIRPLAY_LOG").unwrap_or_else(|_| "warn,rsplayer_airplay=info".into());
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
        .without_time()
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .init();
    rsplayer_plugin_sdk::run(AirPlay::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_id_is_kept_and_locally_administered() {
        let dir = std::env::temp_dir().join(format!("rsplayer-airplay-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let id = device_id(&dir);
        assert_eq!(id[0] & 0x03, 0x02);
        assert_eq!(device_id(&dir), id);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(parse_id("02:00"), None);
    }
}
