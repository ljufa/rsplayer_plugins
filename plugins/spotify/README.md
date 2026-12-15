# Spotify Connect

RSPlayer shows up as a speaker in the Spotify apps (phone, desktop, web) on your local network. Pick it, and Spotify plays through RSPlayer: its output, DSP and volume apply, and the player page shows the track with its cover. Built on [librespot](https://github.com/librespot-org/librespot), which is not affiliated with Spotify.

**Needs Spotify Premium.** Audio is Ogg Vorbis, at most 320 kbit/s.

## Using it

1. Install the plugin (see the main README) and restart RSPlayer.
2. In a Spotify app on the same network, open the device list and pick **RSPlayer**. The app logs the device in; the login is saved in the plugin's data directory (`plugin_data/spotify/credentials.json`), so RSPlayer stays in the list after a restart, also for apps outside your network.
3. While Spotify plays, RSPlayer's buttons control it: play, pause, next, previous, seek and volume. RSPlayer's volume and the app's volume slider follow each other.
4. Playing anything in RSPlayer itself (a queue song, a radio station, Back to queue) pauses Spotify. Pressing play in the app takes the output back.

To log out, delete `credentials.json` and restart RSPlayer.

## Settings

| Key | Default | |
|-----|---------|--|
| `device_name` | `RSPlayer` | The name in the apps' device list |
| `bitrate` | `320` | `96`, `160` or `320` kbit/s |
| `normalisation` | `false` | Spotify's loudness leveling |
| `discovery_port` | `43210` | TCP port the apps connect to for the login, `0` for any |
| `network_address` | empty | The address to announce; empty picks the LAN address |

## Firewall

The apps find the device with mDNS (UDP 5353) and log in on `discovery_port` (TCP). Playback itself only uses outgoing connections. With firewalld:

```sh
sudo firewall-cmd --permanent --add-service=mdns --add-port=43210/tcp && sudo firewall-cmd --reload
```

## When the apps do not see RSPlayer

- Check the firewall (above), and that the phone is on the same network, not a guest network that isolates clients.
- With several networks (Docker, VPN), the plugin announces the address of the default route. Set `network_address` to the LAN address if that is the wrong one.
- RSPlayer's log shows `[plugin:spotify]` lines: the announced address, logins, tracks.

## Notes

- A multiroom group follower does not play Spotify (the group leader can).
- The device id is random and kept in `plugin_data/spotify/device_id`.
- When Spotify changes its protocol, librespot (and this plugin) need an update; RSPlayer itself does not.
