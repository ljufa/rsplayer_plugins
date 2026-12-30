# RSPlayer Plugins

Plugins for [RSPlayer](https://github.com/ljufa/rsplayer): services that live outside the player itself. Each plugin is a separate program that RSPlayer starts and talks to over stdin/stdout. Needs RSPlayer 6.0.0 or newer.

| Plugin | What it does | Status |
|--------|--------------|--------|
| [spotify](plugins/spotify) | Spotify Connect: RSPlayer shows up as a speaker in the Spotify apps (Premium needed). Built on [librespot](https://github.com/librespot-org/librespot). | Beta |
| [upnp](plugins/upnp) | UPnP/DLNA renderer: control apps on the network play to RSPlayer. | Beta |
| [airplay](plugins/airplay) | AirPlay receiver: RSPlayer shows up as a speaker on iPhones, iPads and Macs. Built on [shairplay](https://github.com/metaneutrons/shairplay-rust). | Beta |
| [event-logger](plugins/event-logger) | Writes player events to a file. Template for event listeners. | Example |
| [test-tone](plugins/test-tone) | Plays test tones like a streaming app would. Template for receivers, not for everyday use. | Example |

## Installing

If RSPlayer came from `install.sh` or its apt/dnf repository:

```bash
sudo apt install rsplayer-plugin-spotify   # Debian, Ubuntu, Raspberry Pi OS
sudo dnf install rsplayer-plugin-spotify   # Fedora
```

Otherwise download from the [releases](https://github.com/ljufa/rsplayer_plugins/releases):

- **deb/rpm** (x86_64, arm64, 32-bit Raspberry Pi): `sudo apt install ./rsplayer-plugin-spotify_<version>_<arch>.deb`. Installs into `/usr/lib/rsplayer/plugins/` and restarts the RSPlayer service.
- **Archive** (Docker, Flatpak, Snap, anything else): unpack into the `plugins` folder of RSPlayer's data directory (`/opt/rsplayer` for the server) and restart RSPlayer. A plugin there overrides a packaged one with the same id.

Restart the desktop app after installing. Plugins are switched on/off and configured in RSPlayer under Settings → Plugins. User guide: [docs.rsplayer.de/#/plugins](https://docs.rsplayer.de/#/plugins).

**A plugin runs with RSPlayer's permissions. Only install plugins you trust.**

## Development

Protocol, manifest and host behavior: [Plugins Architecture](https://github.com/ljufa/rsplayer/blob/main/docs/plugins_architecture.md). Requires the Rust version in `rust-toolchain.toml` (same as RSPlayer). The SDK is pinned to an RSPlayer commit in the root `Cargo.toml`.

```bash
cargo build                                                   # all plugins
scripts/package.sh spotify --install ../rsplayer/.run         # install for `cargo make run_local`
scripts/package.sh spotify --packages                         # archive + deb + rpm in dist/
scripts/package.sh spotify --cross --target aarch64-unknown-linux-gnu --packages   # Pi 4/5 (armv6: arm-unknown-linux-gnueabihf)
```

`--cross` uses Docker and RSPlayer's cross images, so plugins link against the same glibc as RSPlayer. To work on the SDK and a plugin together, add an untracked `.cargo/config.toml`:

```toml
[patch."https://github.com/ljufa/rsplayer"]
rsplayer_plugin_sdk = { path = "../rsplayer/crates/plugin_sdk" }
rsplayer_plugin_api = { path = "../rsplayer/crates/plugin_api" }
```

### Writing a plugin

1. Copy `plugins/event-logger` (listener) or `plugins/test-tone` (receiver) to `plugins/<id>` (lowercase letters, digits, `-`, `_`).
2. Edit `Cargo.toml` (package name = directory name) and `plugin.toml` (id, name, capabilities, executable, settings).
3. Implement `rsplayer_plugin_sdk::Plugin` and call `rsplayer_plugin_sdk::run` from `main`. Log to stderr; stdout is the protocol.
4. `scripts/package.sh <id> --install ../rsplayer/.run`, start RSPlayer and watch for `[plugin:<id>]` log lines.

### Releasing

1. Bump `version` in the plugin's `plugin.toml` and `Cargo.toml` (must match) and commit.
2. Push a tag `<id>-v<version>` (e.g. `spotify-v0.1.0`). `release.yml` builds x86_64, aarch64 and armv6 and creates a GitHub release with archives and deb/rpm packages.
3. Publish the packages to RSPlayer's signed apt/dnf repository:

   ```bash
   gh workflow run pkg-repo.yml -R ljufa/rsplayer -f repository=ljufa/rsplayer_plugins -f tag=spotify-v0.1.0
   ```

## License

MIT, see [LICENSE](LICENSE). A plugin may use another license if its dependencies require it; it then says so in its own directory.
