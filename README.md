# assemblrr v2

Single-binary Rust local infrastructure daemon, CLI, and interactive `ratatui` terminal console for personal media stacks (Docker Compose orchestration, service wiring including optional Seerr and SABnzbd, unified TMDB + Jellyfin + `*arr` catalog, and playback handoff).

Designed both as the companion user-level daemon for [`naelu`](https://github.com/soulis-1256/naelu) and as a standalone SSH-friendly terminal console for self-hosted servers.

> **Note:** Bash v1 remains untouched on `main` and `dev` until v2 is fully verified and promoted.

## Workspace Layout

- `crates/assemblrr-protocol` — Pure `serde` HTTP & WebSocket DTOs
- `crates/assemblrr-core` — Core engine (config, preflight, canonical setup schema, embedded Compose overlays, Docker runner, typed service clients, unified catalog, requests, playback relay)
- `crates/assemblrr` — Single binary (`assemblrr` TUI console, `assemblrr setup`, `assemblrr daemon`, `assemblrr status|start|stop|restart|logs`)

## Quick Start

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo run -p assemblrr             # Launch interactive ratatui TUI (auto-starts daemon)
cargo run -p assemblrr -- daemon   # Run daemon in the foreground
```

## TUI, daemon, and stack commands

| Command | Effect |
| --- | --- |
| `assemblrr` or `assemblrr tui` | Launch the interactive `ratatui` console (auto-starts the local daemon if needed; opens Setup Wizard if not yet installed, or the 5-tab Stack/Settings/Sources/Activity/System dashboard). |
| `assemblrr setup` | Launch the schema-driven Setup Wizard in CLI/server mode (`seerr_enabled` defaults to `true`). |
| `assemblrr daemon up` or `daemon start` | Start the daemon in the background and wait for an authenticated response. |
| `assemblrr daemon status` | Check the daemon and token without querying Docker. |
| `assemblrr daemon down` or `daemon stop` | Request a graceful daemon shutdown. Containers keep running. |
| `assemblrr up` or `start` | Start the configured Docker stack through the daemon. |
| `assemblrr status` | Show container health. |
| `assemblrr logs <service> [--tail N]` | Print recent Docker container logs for a service. |
| `assemblrr down` or `stop` | Stop the stack. The daemon keeps running. |

Use `assemblrr daemon` or `assemblrr daemon run` for foreground logs.
Background startup leaves login preferences unchanged. Use `assemblrr daemon install`
to configure automatic startup.

For a separate local instance, choose a distinct `--port`, `--state-dir`, and
`--config`. Use the same port and state directory for subsequent commands.
The corresponding environment variables are `ASSEMBLRR_PORT`,
`ASSEMBLRR_STATE_DIR`, and `ASSEMBLRR_CONFIG`.

## Recovering unfinished changes

If setup or a Settings change stops partway through, Naelu shows the completed
services and the work that remains. Choose **Resume changes** from setup,
Settings, or the sign-in screen. Restarting the daemon alone never resumes an
apply. If the inputs need correction, choose **Review setup** or **Review
settings** and save the corrected values. Saving replaces the previous request
and carries over unfinished work.

The daemon writes a private journal next to the configuration file, usually
`config.toml.pending.json`. Treat it like a password file. It can contain new
credentials until startup succeeds and prior logins until the corresponding
services accept the change. On Unix its permissions are `0600`. Keep it out of
support logs. The daemon removes it when configuration finishes successfully.

Services update independently. A crash after a service accepts a change but
before the daemon saves its progress can cause that step to run again. A
warning can leave a service pending even when you can already sign in.

## License

GNU General Public License v3.0. See [LICENSE](LICENSE).
