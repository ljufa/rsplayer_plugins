# AirPlay receiver

RSPlayer shows up as a speaker on iPhones, iPads and Macs on your local network. Pick it as the output, and the device plays through RSPlayer: its output, DSP and volume apply.

Built on [shairplay](https://github.com/metaneutrons/shairplay-rust). Not affiliated with, or approved by, Apple.

## Using it

1. Install the plugin (see the main README) and restart RSPlayer.
2. Open the firewall if there is one (below).
3. On the iPhone, open Control Center, tap the AirPlay icon and pick **RSPlayer**.
4. RSPlayer's play, pause, next and previous control the device.
5. Playing anything in RSPlayer itself pauses the device. Pressing play there takes the output back.

## What to expect

- Classic AirPlay (AirPlay 1): lossless 44.1 kHz/16-bit stereo. No AirPlay 2, so no multi-room from Apple devices, and no video.
- The device's volume slider sets RSPlayer's volume. iPhones ignore volume changes in the other direction.
- Seeking works on the device only.
- Title and cover appear when the app sends them; otherwise RSPlayer shows "AirPlay".
- Packets lost on Wi-Fi are not requested again: poor reception causes short dropouts.

## Settings

| Key | Default | |
|-----|---------|--|
| `device_name` | `RSPlayer` | The name on Apple devices |
| `port` | `5000` | TCP port the devices connect to |
| `network_address` | empty | Announce on the network with this address of the computer; empty picks the LAN address |

## Firewall

Devices find RSPlayer with mDNS (UDP port 5353), connect to `port` (TCP), and send audio to UDP ports that change with every session. So allow your local network rather than single ports. With firewalld (use your own network's address):

```sh
sudo firewall-cmd --permanent --add-rich-rule='rule family=ipv4 source address=192.168.1.0/24 accept' && sudo firewall-cmd --reload
```

## When it does not work

- **Not in the list:** check the firewall, and that the device is on the same network, not a guest network that isolates clients. In Docker, RSPlayer needs host networking.
- **"Unable to connect":** see RSPlayer's log for `[plugin:airplay]` lines. (If there are none, add `plugin_host=info` to `RUST_LOG` in RSPlayer's environment, for the service in `/opt/rsplayer/env`.) `RSPLAYER_AIRPLAY_LOG=debug` in RSPlayer's environment logs the whole conversation, including track titles.

## Notes

- There is no password: anyone on the local network can play to RSPlayer.
- A multiroom group follower does not play AirPlay (the group leader can).
- The device id is random and kept in `plugin_data/airplay/device_id`.

## Licenses and the AirPort key

The plugin's own code is MIT. shairplay is LGPL-3.0-or-later and linked into the program; to use a changed shairplay, point `Cargo.toml` at it and rebuild.

iPhones play only to speakers that prove they know Apple's AirPort Express key. shairplay contains that key, which others extracted from the device and published years ago; Shairport Sync and similar projects use it too. Apple has not licensed this use. The plugin is built without shairplay's FairPlay code.
