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
- **System tray / menubar**: live color-coded status icon (green / amber / slate / red), per-tunnel enable/open/copy submenu, and silent startup at login.
- **Hybrid auto-updates**:
  - **macOS:** bundled **Sparkle 2** (`appcast.xml` + EdDSA signing generated automatically per release tag).
  - **Windows:** built-in GitHub Releases checker with strict `SHA256SUMS.txt` verification and silent Inno Setup upgrade.
  - **Package-manager friendly:** honors `SISH_CLIENT_DISABLE_AUTO_UPDATE=1`, `DISABLE_AUTOUPDATER=1`, `DISABLE_AUTO_UPDATE=1`, `NO_UPDATE_NOTIFIER=1`, `.no-auto-update` marker files, and automatically detects Scoop installs.

---

## Installation

Download prebuilt binaries from [**GitHub Releases**](https://github.com/marknefedov/sish-client/releases/latest):

### Windows (x64)
- **Installer (recommended, winget / Chocolatey compatible):** download and run `sish-client-windows-x64-setup.exe`.
  - Installs to `%LOCALAPPDATA%\Programs\sish-client` (per-user, no UAC) or `C:\Program Files\sish-client` (`/ALLUSERS`).
  - Registers in Installed Apps with clean uninstaller, Start Menu shortcut, and optional login autostart.
  - After a successful in-app update, the client restarts in the tray even when Autostart is off. Ordinary silent package installs do not launch the client.
  - Silent install flags: `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CURRENTUSER` (or `/ALLUSERS`).
- **Portable / Scoop:** download `sish-client-windows-x64.zip` (a ready-to-use Scoop manifest with `autoupdate` is included in [`packaging/scoop/sish-client.json`](packaging/scoop/sish-client.json)).

### macOS 14+ (Apple Silicon)

Copy **`sish-client.app`** from the DMG or ZIP to `/Applications` or `~/Applications` and open the installed copy. Keep only one copy installed. The app is ad-hoc signed, so Gatekeeper may prompt on first launch. A [Homebrew cask](packaging/homebrew/sish-client.rb) is also available.

- **Autostart** registers the app for the current user with [SMAppService.mainApp](https://developer.apple.com/documentation/servicemanagement/smappservice/mainapp). The switch is available before the first registration. Running a bare executable without an app bundle disables the switch.
- If macOS requires approval, click **Approve Autostart…** to open **System Settings → General → Login Items**. Allow sish-client under **Open at Login**. Returning to the window refreshes its status.
- At login, only the menu bar icon appears. Opening the app in Finder shows the window. Closing the window keeps tunnels running. **Quit** stops the app until you open it again or log in with Autostart enabled. There is no Dock icon.

**Upgrading from v0.2.1 or earlier** — If you used Autostart, turn it off in the old version before upgrading, then enable it in the new version. If you already upgraded, enable the new login item, confirm it is enabled in macOS, then move `~/Library/LaunchAgents/sish-client.plist` to the Trash before your next login. The new app never reads or removes that file. Leaving both enabled can start two copies.

Sparkle verifies the update ZIP with the existing EdDSA key. [Ad-hoc signatures](https://developer.apple.com/documentation/security/seccodesignatureflags/adhoc) provide no stable signing identity, so check Autostart after an update. If needed, enable it again or approve it in System Settings. The app never re-registers on launch or overrides revoked approval.

### Disabling Auto-Updates (Homebrew / Scoop / Chocolatey / winget)

To let a package manager handle upgrades instead of the built-in updater / Sparkle, use any of:
- Environment variables (set to `1` / `true`):
  - `SISH_CLIENT_DISABLE_AUTO_UPDATE=1`
  - `DISABLE_AUTOUPDATER=1`
  - `DISABLE_AUTO_UPDATE=1`
  - `NO_UPDATE_NOTIFIER=1`
- Place an empty `.no-auto-update` file next to the binary or inside the config directory (done automatically by the Scoop manifest).
- Scoop installations under `...\scoop\apps\...` automatically disable self-updates.
- Set `auto_update = false` in `config.toml`.

---

## Configuration

Use **Autostart** in the app to change the system login item. Older `auto_launch` entries are ignored and dropped the next time the config is saved. The `start_minimized` setting still controls window visibility on manual launch.

Stored as TOML:
- **Windows:** `%APPDATA%\sish-client\config.toml`
- **macOS:** `~/Library/Application Support/sish-client/config.toml`
- Override path with `SISH_CLIENT_CONFIG=/path/to/config.toml`.

Example `config.toml`:

```toml
start_minimized = false
auto_update = true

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
- `--minimized` / `-m`: start directly in the system tray / menubar without opening the window. Windows, Linux and FreeBSD autostart use this flag. macOS detects a [login Apple Event](https://developer.apple.com/documentation/coreservices/1556410-launch_apple_event_constants/keyaelaunchedasloginitem) instead. Set `start_minimized = true` to also hide the window on manual startup.

---

## Build from Source

Use the current stable Rust toolchain (Edition 2024). Windows installer builds use Inno Setup 7.1.1 x64.

```sh
cargo test
cargo build --release
```

### Verifying login on a Mac

Use a packaged build with `start_minimized = false`. Test each install location separately.

1. Enable Autostart, log out with window restoration off, and log back in. Check for one menu bar icon, no window and no Dock icon.
2. Open the app in Finder, close the window and reopen it. Choose **Quit** and verify it stays stopped. Open it again manually.
3. Change the login item in System Settings and return to the window. Check that the control reflects the change without re-enabling the item. Disable Autostart and verify the next login leaves the app stopped.
4. With Autostart enabled, apply a Sparkle update in place. Check registration and repeat the login test.

## License

Apache-2.0 / MIT
