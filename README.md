# RSPlayer Plugins

Plugins for [RSPlayer](https://github.com/ljufa/rsplayer): integrations with online services and other software that live outside the player itself.

A plugin is a separate program that RSPlayer starts and talks to over its stdin and stdout. The protocol, the manifest format and how RSPlayer runs plugins are described in RSPlayer's [Plugins Architecture](https://github.com/ljufa/rsplayer/blob/main/docs/plugins_architecture.md).

## Plugins

| Plugin | What it does | Status |
|--------|--------------|--------|
| [event-logger](plugins/event-logger) | Writes player events to a file. The template for event listeners. | Works |
| [test-tone](plugins/test-tone) | A receiver that plays test tones, as if a phone app streamed to RSPlayer. The template for receivers; not for everyday use (it takes over the output shortly after RSPlayer starts). | Works |
| [spotify](plugins/spotify) | Spotify Connect: RSPlayer shows up as a speaker in the Spotify apps (Premium needed). Built on [librespot](https://github.com/librespot-org/librespot). | Beta |

## Installing a plugin

RSPlayer never downloads plugins: you install them, like RSPlayer itself.

**Linux packages.** Each plugin is a deb and rpm package named `rsplayer-plugin-<id>` (attached to the releases of this repository). It installs into `/usr/lib/rsplayer/plugins/<id>/` and restarts the RSPlayer service:

```bash
sudo apt install ./rsplayer-plugin-spotify_0.1.0_arm64.deb     # Debian, Ubuntu, Raspberry Pi OS
sudo dnf install ./rsplayer-plugin-spotify-0.1.0-1.x86_64.rpm  # Fedora
```

The desktop app finds packaged plugins too (restart it). Packages need an RSPlayer with plugin support (6.0.0 or newer).

Once published to RSPlayer's apt/dnf repository (where RSPlayer itself comes from when installed with `install.sh`), plugins install and update with the system: `sudo apt install rsplayer-plugin-spotify` or `sudo dnf install rsplayer-plugin-spotify`.

**Archives (any system).** Unpack the plugin's archive into the `plugins/` directory of RSPlayer's data directory and restart RSPlayer. Each plugin gets its own folder:

```text
<data dir>/plugins/event-logger/plugin.toml
<data dir>/plugins/event-logger/event_logger
```

The data directory is `/opt/rsplayer` for the Linux server packages and the working directory when running RSPlayer by hand. A plugin there hides a packaged one with the same id, so an archive can override a package. A plugin runs unless it is disabled in RSPlayer's settings.

**A plugin is a program running with RSPlayer's permissions.** Only install plugins you trust.

## Building

Requires Rust (the version in `rust-toolchain.toml`, the same as RSPlayer's). The SDK comes from the [RSPlayer repository](https://github.com/ljufa/rsplayer), pinned to a commit in the root `Cargo.toml`.

```bash
cargo build                                   # all plugins
scripts/package.sh event-logger               # dist/event-logger-<version>-<target>.tar.gz
scripts/package.sh event-logger --install ../rsplayer/.run   # and install for `cargo make run_local`
scripts/package.sh spotify --packages         # also the deb and rpm (cargo-deb, cargo-generate-rpm)
scripts/package.sh spotify --cross --target aarch64-unknown-linux-gnu --packages   # Raspberry Pi 4/5
scripts/package.sh spotify --cross --target arm-unknown-linux-gnueabihf --packages # Raspberry Pi Zero/1
```

To change the SDK and a plugin together, build against a local RSPlayer checkout next to this one with an untracked `.cargo/config.toml` (ignored by git):

```toml
[patch."https://github.com/ljufa/rsplayer"]
rsplayer_plugin_sdk = { path = "../rsplayer/crates/plugin_sdk" }
rsplayer_plugin_api = { path = "../rsplayer/crates/plugin_api" }
```

`--cross` builds in Docker with [cross](https://github.com/cross-rs/cross) and RSPlayer's cross images (`Cross.toml`), so plugins link against the same glibc as RSPlayer's releases. A plugin with packages has `[package.metadata.deb]` and `[package.metadata.generate-rpm]` in its `Cargo.toml` (see `plugins/spotify`); `packaging/debian` holds the maintainer scripts they share.

## Releasing a plugin

1. Bump `version` in the plugin's `plugin.toml` and `Cargo.toml` (they must match), and commit.
2. Push a tag `<id>-v<version>`, e.g. `git tag spotify-v0.1.0 && git push originpublic spotify-v0.1.0`.
3. `.github/workflows/release.yml` checks the tag against the plugin's version, builds it for x86_64, aarch64 and armv6 (32-bit Raspberry Pi) in RSPlayer's cross images, and creates a GitHub release with the archives and, for plugins with `[package.metadata.deb]`, the deb and rpm packages.
4. To publish the packages to RSPlayer's apt/dnf repository (signed with RSPlayer's key, which this repository does not have), run in the RSPlayer repository:

   ```bash
   gh workflow run pkg-repo.yml -R ljufa/rsplayer -f repository=ljufa/rsplayer_plugins -f tag=spotify-v0.1.0
   ```

   Not before RSPlayer 6.0.0 is in that repository: the packages depend on it.

## Writing a plugin

1. Copy `plugins/event-logger` (an event listener) or `plugins/test-tone` (a receiver) to `plugins/<your-id>`. The id is lowercase letters, digits, `-` and `_`, and must match the directory RSPlayer installs it in.
2. Edit `Cargo.toml` (package name = directory name) and `plugin.toml` (id, name, capabilities, executable, settings).
3. Implement `rsplayer_plugin_sdk::Plugin` and call `rsplayer_plugin_sdk::run` from `main`. Log to stderr; stdout belongs to the protocol.
4. `scripts/package.sh <your-id> --install ../rsplayer/.run`, then start RSPlayer and watch its log for `[plugin:<your-id>]` lines.

## License

MIT, see [LICENSE](LICENSE). A plugin may use another license if its dependencies require it; it then says so in its own directory.
