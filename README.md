# assemblrr v2

Single-binary Rust local infrastructure daemon, CLI, and interactive `ratatui` terminal console for personal media stacks (Docker Compose orchestration, service wiring including Seerr & optional SABnzbd, unified Seerr/TMDB + Jellyfin + `*arr` catalog, and playback handoff).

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
| `assemblrr` or `assemblrr tui` | Launch the interactive `ratatui` console (auto-starts the local daemon if needed; opens Setup Wizard if not yet installed, or the 5-tab Stack/Settings/Sources/Activity/Daemon dashboard). |
| `assemblrr setup` | Launch the guided Setup Wizard in the terminal UI. |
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

### Console shortcuts

From any dashboard tab, press `w` to open Setup at step one. Press `?` for help.
In Stack, select a service with ↑/↓, press `o` for its web UI or Enter for logs.
Over SSH, use the forwarding command in Daemon and open the URL locally.

In Setup, Tab or → goes forward and Shift+Tab or ← goes back, including from Review.
Enter edits a field or applies the configuration on Review. Esc closes an editor or
picker first, then exits Setup to the previous tab. On first installation Esc quits
the console. The console asks before discarding wizard edits.

### Library updates

The daemon watches `media/movies` and `media/tv` for changes, including individual
episodes and replacement files. It checks for missed changes at startup and every
five minutes, or every 30 seconds if filesystem notifications are unavailable.
Once a root contains video, the daemon adds an empty `.assemblrr-library`
file there. Jellyfin can then recognize the last deletion without mistaking
the empty directory for a disconnected drive. The daemon never creates this
marker in an empty mount point.

Every four seconds it checks Jellyfin’s scan status. If the library changed
after the last successful scan began, the daemon requests another scan.
Once Jellyfin catches up, the daemon sends `library.changed` to Naelu and asks
Seerr to refresh its library and availability. Removing a request in Seerr
leaves existing files alone. Use **Delete Files** to remove media.

Naelu and Seerr keep separate request histories. Cancelling an incoming movie
upgrade preserves the playable copy. Deleting a title removes its managed files
and cancels matching transfers. If the manager removes a title but Jellyfin
cannot confirm the change, the API reports a partial failure.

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
