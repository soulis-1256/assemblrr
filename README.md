<h1 align="center">assemblrr v2</h1>

<p align="center">
  A single-binary Rust daemon, CLI, and terminal console for personal media stacks — companion backend for <a href="https://github.com/soulis-1256/naelu">Naelu</a> and Naelu Android.
</p>

> **Note:** Bash v1 remains untouched on `main` and `dev` while v2 is developed on this branch.

---

## Features

- **Guided stack setup:** Manages Docker Compose overlays and wires Jellyfin, Radarr, Sonarr, Prowlarr, Bazarr, Seerr, qBittorrent, VPN, and optional SABnzbd from one config.
- **Unified catalog & requests:** Merges Seerr discovery, Jellyfin availability, and live Radarr/Sonarr/qBittorrent transfers over a single HTTP + WebSocket API.
- **Remote clients over one port:** Listens on port `47821` with strict loopback-only host admin (`/v1/setup/*`, `/v1/stack/*`, `/v1/daemon/*`), Jellyfin-authenticated cinema access, synced per-user Saved titles & Request history, and a single-port Jellyfin media proxy for mobile clients.
- **Interactive TUI & CLI:** Built-in `ratatui` console for local or SSH management alongside scriptable CLI commands.

---

## Usage

| Command | Action |
| :--- | :--- |
| `assemblrr` | Open the interactive terminal console (starts the daemon automatically) |
| `assemblrr setup` | Run the guided setup wizard |
| `assemblrr daemon` | Run the daemon in the foreground (`daemon up`, `daemon down`, `daemon status`, `daemon install`) |
| `assemblrr up` / `down` | Start or stop the Docker media stack |
| `assemblrr status` | Show container health |
| `assemblrr logs <service>` | View recent logs for a service |

Configure a separate instance via `--bind`, `--port`, `--state-dir`, and `--config` (or `ASSEMBLRR_BIND`, `ASSEMBLRR_PORT`, `ASSEMBLRR_STATE_DIR`, `ASSEMBLRR_CONFIG`).

---

## Build & Test

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo run -p assemblrr
```

Workspace crates:
- `crates/assemblrr-protocol` — shared HTTP & WebSocket types
- `crates/assemblrr-core` — config, Compose overlays, service clients, catalog, requests, playback, and profile sync
- `crates/assemblrr` — daemon, CLI, and `ratatui` TUI

---

## License

Licensed under the [GNU General Public License v3.0 or later](LICENSE) (`GPL-3.0-or-later`).
