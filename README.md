<p align="center">
  <img src="assets/icon.png" alt="sish-client icon" width="96" />
</p>

<h1 align="center">sish-client</h1>

<p align="center">
  Cross-platform native tray/menubar daemon written in <strong>Rust</strong> with <strong>GPUI</strong> and <strong>russh</strong> for managing <a href="https://github.com/antoniomika/sish">sish</a> SSH reverse tunnels.
</p>

<p align="center">
  <a href="https://github.com/marknefedov/sish-client/releases/latest"><strong>Download Latest Release (Windows x64 &amp; macOS ARM64)</strong></a>
</p>

---

## Screenshots

### Dark Mode
![sish-client dark mode](docs/screenshot-dark.png)

### Tunnel Editor & Live Logs
![sish-client editor and logs](docs/screenshot-editor.png)

### Light Mode
![sish-client light mode](docs/screenshot-light.png)

---

## Features

- **Native GPUI interface** (DirectX on Windows, Metal on macOS) — closing the window minimizes cleanly to the system tray / menubar while tunnels keep running in the background.
- **Pure-Rust SSH (`russh`)** — no `ssh.exe` / OpenSSH subprocesses, built-in SSH keepalives, TOFU host-key verification (`known_hosts` persisted in config), live connection & traffic counters (`↓` / `↑`).
- **Two trigger modes per tunnel**:
  - **When local port is open** (`on_local_port`): polls the local port (e.g. `127.0.0.1:3773` for T3 Code) and opens the reverse tunnel only while your local service is running.
  - **Always on** (`always`): keeps the tunnel connected continuously.
- **Resilient reconnects**: exponential backoff (`3s → 30s`) plus automatic sleep/wake jump detection to immediately recycle stale sockets after hibernation or lid close.
- **System tray / menubar**: live color-coded status icon (green / amber / slate / red), per-tunnel enable/open/copy submenu, and OS login autostart (`--minimized`).

---

## Installation

Download prebuilt binaries from [**GitHub Releases**](https://github.com/marknefedov/sish-client/releases/latest):

### Windows (x64)
- **Installer (recommended, winget / Chocolatey compatible):** download and run `sish-client-windows-x64-setup.exe`.
  - Installs to `%LOCALAPPDATA%\Programs\sish-client` (per-user, no UAC) or `C:\Program Files\sish-client` (`/ALLUSERS`).
  - Registers in Installed Apps with clean uninstaller, Start Menu shortcut, and optional login autostart.
  - Silent install flags: `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CURRENTUSER` (or `/ALLUSERS`).
- **Portable / Scoop:** download `sish-client-windows-x64.zip` (a ready-to-use Scoop manifest with `autoupdate` is included in [`packaging/scoop/sish-client.json`](packaging/scoop/sish-client.json)).

### macOS (Apple Silicon / ARM64)
- Download `sish-client-macos-arm64.dmg` (or `sish-client-macos-arm64.zip`) and drag **`sish-client.app`** to `/Applications`.
- Because the app is unsigned (ad-hoc signed), macOS Gatekeeper may warn on first launch. Clear the quarantine attribute once:
  ```sh
  xattr -cr /Applications/sish-client.app
  ```
- Launch `sish-client.app` — it runs in the menubar (no Dock icon when the window is closed).

---

## Configuration

Stored as TOML:
- **Windows:** `%APPDATA%\sish-client\config.toml`
- **macOS:** `~/Library/Application Support/sish-client/config.toml`
- Override path with `SISH_CLIENT_CONFIG=/path/to/config.toml`.

Example `config.toml`:

```toml
start_minimized = false
auto_launch = true
dark_mode = true

[[tunnels]]
id = "t3-workstation"
name = "T3 Code"
enabled = true
sish_host = "tunnels.example.com"
sish_port = 2222
username = "dev"
private_key_path = "~/.ssh/id_ed25519"
subdomain = "t3-workstation"
remote_port = 80
local_host = "127.0.0.1"
local_port = 3773
trigger_mode = "on_local_port"
keepalive_interval_secs = 15
keepalive_max = 3
poll_interval_secs = 3
stop_after_misses = 2
```

CLI flags:
- `--minimized` / `-m`: start directly in the system tray / menubar without opening the window (used automatically by OS autostart).

---

## Build from Source

Requires Rust 1.89+ (Edition 2024):

```sh
cargo test
cargo build --release
```

## License

Apache-2.0 / MIT
