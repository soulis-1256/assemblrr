# assemblrr v2

Single-binary Rust local infrastructure daemon and CLI for personal media stacks (Docker Compose orchestration, service wiring, unified TMDB + Jellyfin + `*arr` catalog, and playback handoff).

Designed as the companion user-level daemon for [`naelu`](https://github.com/soulis-1256/naelu) (and standalone CLI/TUI workflows in Milestone 4).

> **Note:** Bash v1 remains untouched on `main` and `dev` until v2 is fully verified and promoted.

## Workspace Layout

- `crates/assemblrr-protocol` — Pure `serde` HTTP & WebSocket DTOs
- `crates/assemblrr-core` — Core engine (config, preflight, canonical setup schema, embedded Compose overlays, Docker runner, typed service clients, unified catalog, requests, playback relay)
- `crates/assemblrr` — Single binary (`assemblrr daemon`, `assemblrr status`, `assemblrr start|stop|restart`)

## Quick Start

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo run -p assemblrr -- daemon
```

## License

GNU General Public License v3.0. See [LICENSE](LICENSE).
