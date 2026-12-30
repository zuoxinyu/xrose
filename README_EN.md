<div align="center">
  <img src="crates/xrose-app/assets/logo-mark.png" width="128" alt="Xrose logo" />

  <h1>Xrose</h1>

  <p>
    <strong>A cross-platform desktop networking client built with Rust and GPUI Kit</strong><br />
    Proxy, mesh networking, node health scoring, and link diagnostics in one app
  </p>

  <p>
    <a href="https://github.com/zuoxinyu/xrose/releases">
      <img src="https://img.shields.io/github/v/release/zuoxinyu/xrose?style=flat-square&label=Release&color=0f766e" alt="Latest Release" />
    </a>
    <img src="https://img.shields.io/badge/Platform-Windows%20%7C%20macOS%20%7C%20Linux-2563eb?style=flat-square" alt="Platforms" />
    <img src="https://img.shields.io/badge/Built%20with-Rust%20%2B%20GPUI%20Kit-ea580c?style=flat-square" alt="Built with Rust + GPUI Kit" />
    <a href="LICENSE">
      <img src="https://img.shields.io/badge/License-GPL--3.0--or--later-16a34a?style=flat-square" alt="License: GPL-3.0-or-later" />
    </a>
  </p>

  <p>
    <a href="README.md">简体中文</a> · <strong>English</strong>
  </p>

  <p>
    <a href="#highlights">Highlights</a> ·
    <a href="#work-modes">Work Modes</a> ·
    <a href="#screenshots">Screenshots</a> ·
    <a href="#quick-start">Quick Start</a> ·
    <a href="#cli">CLI</a> ·
    <a href="#documentation">Documentation</a>
  </p>
</div>

> **Xrose** is an open-source cross-platform desktop client from [Project Xristina](docs/MILESTONE.M1.PROJECT-XRISTINA.md). It is officially pronounced **k'rose** (`/k'ɹəʊz/`), and can also be pronounced **ex-rose** (`/ɛks-ɹəʊz/`).

![Xrose Nodes View](docs/screenshots/en/nodes.webp)

## Highlights

- **Mesh Networking Alongside Proxy**: Built-in EasyTier and Tailscale run together with the proxy, with route and DNS conflicts between them resolved automatically. EasyTier supports manual configuration or automatic discovery of remote subnets. Supports both inbound access and outbound exits, with port forwarding, file transfer, device pairing and per-device configuration sharing, and optional remote desktop.
- **Native Desktop Experience**: A native Rust app with low resource usage, translucent window effects on each platform, and a tray flyout for quick actions.
- **Useful Without Any Node**: Ships with a bundled core and rule sets. Out of the box you can view live connections and per-app traffic, block ads, use encrypted DNS, and track traffic history.
- **Broad Protocol Support**: Works with both the sing-box and Xray cores and supports mainstream proxy and VPN protocols. Changes take effect automatically. See [Protocol Support](docs/PROTOCOLS.md) for the full list.
- **Node Health Scoring**: Grades nodes on availability, latency, stability, speed, and reachability, checks access to AI services and streaming platforms, and can switch nodes automatically based on the score.
- **Link Diagnostics**: Visualizes the full path of a request from its source to the target service, and lets you add a routing rule right where you find the problem.
- **Security & Privacy**: The app runs with standard user privileges; actions that need system permissions are handled by a separate **Privilege Helper**. Sensitive data is encrypted locally, and Privacy Mode masks addresses and domains in the UI with one click.
- **AI Assistant Integration (MCP)**: A local AI assistant can view your configuration and live status through MCP, troubleshoot failed connections, and change settings within the permissions you grant. See [MCP Service](docs/MCP.md).

## Work Modes

Switch between three modes at any time; your nodes, outbound groups, and routing rules are kept as they are:

| Mode | Use Case |
| --- | --- |
| **Direct** | Traffic monitoring, ad blocking, and network diagnostics without any node |
| **Proxy** | Route traffic by rules to different nodes, direct, or block |
| **Mesh** | Join a remote virtual LAN, or access the network through a remote device |

## Screenshots

| Node Health & Reachability | Link Diagnostics |
| :---: | :---: |
| ![Node Health Details](docs/screenshots/en/node-health.webp) | ![Link Diagnostics](docs/screenshots/en/diagnostics.webp) |

| Mesh Networking | Live Connections & Traffic Stats |
| :---: | :---: |
| ![Mesh Networks](docs/screenshots/en/mesh.webp) | ![Live Connections](docs/screenshots/en/connections.webp) |

<details>
<summary>Show all additional screenshots (Direct, Subscriptions, Routing, DNS, Logs, Settings, Tray Flyout, About)</summary>

**Direct Mode**

![Direct Mode](docs/screenshots/en/direct.webp)

**Subscriptions**

![Subscriptions](docs/screenshots/en/subscriptions.webp)

**Routing**

![Routing](docs/screenshots/en/routing.webp)

**DNS**

![DNS](docs/screenshots/en/dns.webp)

**Logs**

![Logs](docs/screenshots/en/logs.webp)

**Settings**

![Settings](docs/screenshots/en/settings.webp)

**Tray Flyout**

<p align="center">
  <img src="docs/screenshots/en/tray.webp" width="320" alt="Tray Flyout" />
</p>

**About**

![About](docs/screenshots/en/about.webp)

</details>

## Quick Start

### Install via Package Manager (Recommended)

**macOS (Homebrew)**

```bash
brew tap zuoxinyu/tap
brew install --cask zuoxinyu/tap/xrose
```

**Windows (Scoop)**

```powershell
scoop bucket add xrose https://github.com/zuoxinyu/scoop-bucket
scoop install xrose/xrose
```

### Manual Download

Download the package for your platform from [GitHub Releases](https://github.com/zuoxinyu/xrose/releases):

| Platform | Package Format | Architecture |
| --- | --- | --- |
| macOS | DMG | Apple Silicon, Intel |
| Windows | ZIP (portable) | x64, ARM64 |
| Linux | AppImage, `.deb` | x86_64, aarch64 |
| Arch Linux | `.pkg.tar.zst` | x86_64 |

Choose the **full** bundle (includes the core and rule sets) for a first-time install; the **lite** bundle is only for upgrading an existing installation. See [Release Notes](docs/RELEASE.md) for details.

### First Launch

1. **Get started**: Xrose opens in **Direct** mode. Click **Start** in the title bar to view traffic and connections.
2. **Add nodes**: Import via links, drag-and-drop files, or QR scanning in **Subscriptions** or **Nodes**, then select a node to enter Proxy mode.
3. **TUN & Mesh**: When enabling TUN mode or mesh networking for the first time, follow the prompt to install the **Privilege Helper** once.

<details>
<summary>Blocked by the OS on first launch</summary>

Release builds are not commercially signed, so your OS may block the first launch:

- **macOS**: Open **System Settings → Privacy & Security** and click **Open Anyway**, or run:
  ```bash
  xattr -dr com.apple.quarantine /Applications/Xrose.app
  ```
- **Windows**: Click **More info** → **Run anyway**.

</details>

<details>
<summary>Uninstall & Data Cleanup</summary>

1. **Uninstall the Privilege Helper**: Click **Uninstall** under **Settings → Privilege Helper**, disable launch at login under **Settings → Startup & Window**, then quit Xrose.
2. **Remove the app**: Delete `/Applications/Xrose.app` on macOS; delete the extracted folder on Windows (portable data is removed with it); uninstall via your package manager or delete the AppImage on Linux.
3. **Remove data**:
   - **macOS**: `~/Library/Application Support/io.xrose.Xrose`, `~/Library/Caches/io.xrose.Xrose`
   - **Windows** (non-portable): `%APPDATA%\xrose\Xrose`, `%LOCALAPPDATA%\xrose\Xrose`
   - **Linux**: `~/.config/xrose`, `~/.local/share/xrose`, `~/.cache/xrose`

</details>

<details>
<summary>Build from Source</summary>

- Requires Rust 1.100+.
- Linux needs GTK3, `libxkbcommon`, and `wayland-client` (or X11) development packages; screen QR scanning also needs Clang, PipeWire, XCB, XRandR, D-Bus, GBM, and EGL development packages.
- For a macOS app bundle, run `scripts/build-macos.sh -r --open`; for Windows builds, see [Mesh Documentation](docs/MESH.md#windows-构建).

```bash
cargo run -p xrose-app
```

</details>

## CLI

`xrose-cli` provides headless operation for scripting and diagnostics:

```bash
xrose-cli mode [direct|proxy|mesh]   # View or switch work mode
xrose-cli import ./sub.yaml          # Import nodes or a subscription
xrose-cli check --core sing-box      # Validate configuration
xrose-cli health                     # Show node health scores
xrose-cli doctor                     # Diagnose the network environment
```

Run `xrose-cli --help` for all commands.

## Documentation

The documentation below is currently maintained in Chinese:

- [Protocol Support](docs/PROTOCOLS.md)
- [Node Health Scoring](docs/NODE-HEALTH.md)
- [Mesh Networking](docs/MESH.md)
- [MCP Service](docs/MCP.md)
- [Releases & Packaging](docs/RELEASE.md)
- [Architecture](docs/ARCHITECTURE.md)
- [UI Design Specification](docs/DESIGN.md)
- [Roadmap (Project Xristina)](docs/ROADMAP.md)

## License & Credits

- Xrose is licensed under **GPL-3.0-or-later**; see [LICENSE](LICENSE).
- Built with GPUI / GPUI Kit (Apache-2.0). `sing-box`, `Xray-core`, `EasyTier`, `Tailscale`, and the preset rule sets are governed by their respective open-source licenses.
