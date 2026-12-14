# RSPlayer Plugins

Plugins for [RSPlayer](https://github.com/ljufa/rsplayer): integrations with online services and other software that live outside the player itself.

A plugin is a separate program that RSPlayer starts and talks to over its stdin and stdout. The protocol, the manifest format and how RSPlayer runs plugins are described in RSPlayer's [Plugins Architecture](https://github.com/ljufa/rsplayer/blob/main/docs/plugins_architecture.md).

## Plugins

| Plugin | What it does | Status |
|--------|--------------|--------|
| [event-logger](plugins/event-logger) | Writes player events to a file. The template for event listeners. | Works |
| [test-tone](plugins/test-tone) | A receiver that plays test tones, as if a phone app streamed to RSPlayer. The template for receivers; not for everyday use (it takes over the output shortly after RSPlayer starts). | Works |

Planned: Spotify Connect.

## Installing a plugin

Unpack the plugin's archive into the `plugins/` directory of RSPlayer's data directory and restart RSPlayer. Each plugin gets its own folder:

```text
<data dir>/plugins/event-logger/plugin.toml
<data dir>/plugins/event-logger/event_logger
```

The data directory is `/opt/rsplayer` for the Linux packages and the working directory when running RSPlayer by hand. A plugin runs unless it is disabled in RSPlayer's settings.

**A plugin is a program running with RSPlayer's permissions.** Only install plugins you trust.

## Building

Requires Rust. While the SDK is not published, this repository expects the `rsplayer` repository next to it (`../rsplayer`).

```bash
cargo build                                   # all plugins
scripts/package.sh event-logger               # dist/event-logger-<version>-<target>.tar.gz
scripts/package.sh event-logger --install ../rsplayer/.run   # and install for `cargo make run_local`
scripts/package.sh event-logger --target aarch64-unknown-linux-gnu   # cross build (needs the target's linker)
```

## Writing a plugin

1. Copy `plugins/event-logger` (an event listener) or `plugins/test-tone` (a receiver) to `plugins/<your-id>`. The id is lowercase letters, digits, `-` and `_`, and must match the directory RSPlayer installs it in.
2. Edit `Cargo.toml` (package name = directory name) and `plugin.toml` (id, name, capabilities, executable, settings).
3. Implement `rsplayer_plugin_sdk::Plugin` and call `rsplayer_plugin_sdk::run` from `main`. Log to stderr; stdout belongs to the protocol.
4. `scripts/package.sh <your-id> --install ../rsplayer/.run`, then start RSPlayer and watch its log for `[plugin:<your-id>]` lines.

## License

MIT, see [LICENSE](LICENSE). A plugin may use another license if its dependencies require it; it then says so in its own directory.
