# UPnP/DLNA renderer

RSPlayer shows up as a player (a "media renderer") in UPnP/DLNA control apps on your local network. Pick it, and the app plays through RSPlayer: its output, DSP and volume apply, and the player page shows the track with its cover.

The control app chooses the music, from a media server (MiniDLNA, Jellyfin, a NAS, ...) or any other source it can send as a URL. The plugin fetches and decodes the audio itself.

## Using it

1. Install the plugin (see the main README) and restart RSPlayer.
2. Open the firewall if there is one (below).
3. In a control app on the same network, pick **RSPlayer** as the renderer and play something.
4. RSPlayer's play, pause, previous (back to the start), seek and volume work on the track. Next goes to the next track if the app announced one; otherwise it ends the track, on which most apps send the following one.
5. Playing anything in RSPlayer itself pauses the app's track. Pressing play in the app takes the output back.

Ten seconds after the app stops, RSPlayer shows its own queue again.

## Formats

FLAC, ALAC, WAV, AIFF, MP3, AAC (also in MP4), Ogg Vorbis and raw PCM (`audio/L16`), at the file's sample rate. Tracks play without a gap when the app announces the next one (`SetNextAVTransportURI`) and both have the same sample rate and channels. Opus, DSD, WMA and playlists (M3U, HLS) are not supported; many servers can convert to FLAC or PCM.

## Settings

| Key | Default | |
|-----|---------|--|
| `device_name` | `RSPlayer` | The name in the control apps |
| `port` | `49494` | TCP port the apps connect to, `0` for any |
| `network_address` | empty | Announce only on the network with this address of the computer; empty announces on all |

## Firewall

Apps find the renderer with SSDP (UDP port 1900) and control it on `port` (TCP). With firewalld:

```sh
sudo firewall-cmd --permanent --add-port=1900/udp --add-port=49494/tcp && sudo firewall-cmd --reload
```

## When the apps do not see RSPlayer

- Check the firewall (above), and that the phone is on the same network, not a guest network that isolates clients.
- In Docker, RSPlayer needs host networking: discovery is multicast.
- RSPlayer's log shows `[plugin:upnp]` lines: the announced addresses and port, tracks, errors.

## Notes

- UPnP has no login: anyone on the local network can play to the renderer. It answers only local addresses and opens only `http` and `https` URLs.
- A multiroom group follower does not play UPnP (the group leader can).
- The device id is random and kept in `plugin_data/upnp/device_id`.
- Standard UPnP AV only; OpenHome (playlists kept on the renderer) is not implemented.
