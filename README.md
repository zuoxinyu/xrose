<div align="center">
  <img src="crates/xrose-app/assets/logo-mark.png" width="128" alt="Xrose logo" />

  <h1>Xrose</h1>

  <p>
    <strong>基于 Rust 与 GPUI Kit 构建的跨平台桌面网络客户端</strong><br />
    集代理、异地组网、节点健康评估与链路诊断于一体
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
    <strong>简体中文</strong> · <a href="README_EN.md">English</a>
  </p>

  <p>
    <a href="#核心特性">核心特性</a> ·
    <a href="#工作模式">工作模式</a> ·
    <a href="#界面预览">界面预览</a> ·
    <a href="#快速开始">快速开始</a> ·
    <a href="#cli">CLI</a> ·
    <a href="#文档">文档</a>
  </p>
</div>

> **Xrose** 是 [Project Xristina](docs/MILESTONE.M1.PROJECT-XRISTINA.md) 旗下的开源跨平台桌面客户端，正式读作 **k'rose**（`/k'ɹəʊz/`），口语也可读作 **ex-rose**（`/ɛks-ɹəʊz/`）。

![Xrose 节点页面](docs/screenshots/nodes.webp)

## 核心特性

- **异地组网与代理共存**：内置 EasyTier 与 Tailscale，EasyTier 可手动配置或自动识别远端子网。组网可与代理同时运行，自动处理两者之间的路由与 DNS 冲突；同时支持入站接入与出站出口，提供端口转发、文件互传、设备配对和按授权范围共享配置，并可选支持远程桌面。
- **原生桌面体验**：Rust 原生应用，资源占用低；支持各平台窗口毛玻璃效果，并提供托盘浮窗快速操作。
- **无需节点即可使用**：内置内核与规则集，开箱即可查看实时连接与进程流量、拦截广告、使用加密 DNS 与统计历史流量。
- **广泛的协议支持**：同时支持 sing-box 与 Xray 两种内核，自动适配 Xray 26.12.22 起的新出站格式。Xray 26.2.6 起不再支持跳过证书校验，使用自签名证书时请配置证书指纹或受信任的 CA。完整列表见 [协议支持](docs/PROTOCOLS.md)。
- **节点健康评分**：从可用性、延迟、稳定性、速度与可达性五个方面为节点评级，可检测 AI 服务与流媒体的可用性，并按评分自动切换节点。
- **链路诊断**：以图示展示一次请求从发出到目标服务的完整路径，定位问题后可直接添加路由规则。
- **安全与隐私**：主程序以普通权限运行，需要系统权限的操作交由独立的「提权助手」完成；敏感数据本地加密存储，隐私模式可一键遮罩界面中的地址与域名。
- **AI 助手接入（MCP）**：本机 AI 助手可通过 MCP 查看配置与运行状态、排查失败连接，并在授权范围内修改配置。详见 [MCP 服务](docs/MCP.md)。

## 工作模式

三种模式可随时切换，节点、出站组与路由规则配置保持不变：

| 模式 | 适用场景 |
| --- | --- |
| **直连** | 无节点时的流量监控、去广告与网络诊断 |
| **代理** | 按规则将流量分配到不同节点、直连或拦截 |
| **组网** | 接入异地虚拟局域网，或通过远端设备访问网络 |

## 界面预览

| 节点健康详情与可达性检测 | 链路诊断 |
| :---: | :---: |
| ![节点健康详情](docs/screenshots/node-health.webp) | ![链路诊断](docs/screenshots/diagnostics.webp) |

| 异地组网 | 实时连接与流量统计 |
| :---: | :---: |
| ![异地组网](docs/screenshots/mesh.webp) | ![实时连接](docs/screenshots/connections.webp) |

<details>
<summary>展开查看其余页面截图（直连、订阅、路由、DNS、日志、设置、托盘浮窗、关于）</summary>

**本机直连**

![本机直连](docs/screenshots/direct.webp)

**订阅**

![订阅](docs/screenshots/subscriptions.webp)

**路由**

![路由](docs/screenshots/routing.webp)

**DNS**

![DNS](docs/screenshots/dns.webp)

**日志**

![日志](docs/screenshots/logs.webp)

**设置**

![设置](docs/screenshots/settings.webp)

**托盘浮窗**

<p align="center">
  <img src="docs/screenshots/tray.webp" width="320" alt="托盘浮窗" />
</p>

**关于**

![关于](docs/screenshots/about.webp)

</details>

## 快速开始

### 包管理器安装（推荐）

**macOS（Homebrew）**

```bash
brew tap zuoxinyu/tap
brew install --cask zuoxinyu/tap/xrose
```

**Windows（Scoop）**

```powershell
scoop bucket add xrose https://github.com/zuoxinyu/scoop-bucket
scoop install xrose/xrose
```

### 手动下载安装

前往 [GitHub Releases](https://github.com/zuoxinyu/xrose/releases) 下载对应平台的安装包：

| 平台 | 格式 | 架构 |
| --- | --- | --- |
| macOS | DMG | Apple Silicon、Intel |
| Windows | ZIP（便携版） | x64、ARM64 |
| Linux | AppImage、`.deb` | x86_64、aarch64 |
| Arch Linux | `.pkg.tar.zst` | x86_64 |

初次安装请选择 **full 包**（包含内核与规则集）；**lite 包**仅用于已安装环境的升级。详见 [发布说明](docs/RELEASE.md)。

### 初次使用

1. **开始使用**：首次打开处于「直连」模式，点击顶栏「启动」即可查看流量与连接。
2. **添加节点**：在「订阅」或「节点」页通过链接、文件拖放或扫码导入，选择节点后进入代理模式。
3. **TUN 与组网**：首次开启 TUN 模式或异地组网时，按提示安装一次「提权助手」。

<details>
<summary>首次打开被系统拦截</summary>

当前发布包未经商业签名，首次打开可能被系统拦截：

- **macOS**：在「系统设置 → 隐私与安全性」点击 **仍要打开**，或在终端执行：
  ```bash
  xattr -dr com.apple.quarantine /Applications/Xrose.app
  ```
- **Windows**：在提示窗口点击 **详细信息** → **仍要运行**。

</details>

<details>
<summary>卸载与数据清理</summary>

1. **卸载提权助手**：在「设置 → 提权助手」点击 **卸载**，并在「设置 → 启动与窗口」关闭开机启动，然后退出 Xrose。
2. **删除应用**：macOS 删除 `/Applications/Xrose.app`；Windows 删除解压目录（便携版数据一并删除）；Linux 使用包管理器卸载或删除 AppImage。
3. **清理数据**：
   - **macOS**：`~/Library/Application Support/io.xrose.Xrose`、`~/Library/Caches/io.xrose.Xrose`
   - **Windows**（非便携版）：`%APPDATA%\xrose\Xrose`、`%LOCALAPPDATA%\xrose\Xrose`
   - **Linux**：`~/.config/xrose`、`~/.local/share/xrose`、`~/.cache/xrose`

</details>

<details>
<summary>从源码构建</summary>

- 需要 Rust 1.100+。
- Linux 需要 GTK3、`libxkbcommon` 与 `wayland-client`（或 X11）开发库；屏幕扫码另需 Clang、PipeWire、XCB、XRandR、D-Bus、GBM 与 EGL 开发库。
- macOS 打包运行 `scripts/build-macos.sh -r --open`；Windows 构建见 [组网文档](docs/MESH.md#windows-构建)。

```bash
cargo run -p xrose-app
```

</details>

## CLI

`xrose-cli` 提供无界面操作，适合脚本与诊断：

```bash
xrose-cli mode [direct|proxy|mesh]   # 查看或切换工作模式
xrose-cli import ./sub.yaml          # 导入节点或订阅
xrose-cli check --core sing-box      # 校验配置
xrose-cli health                     # 查看节点健康评分
xrose-cli doctor                     # 网络环境诊断
```

完整命令见 `xrose-cli --help`。

## 文档

- [协议支持](docs/PROTOCOLS.md)
- [节点健康评分机制](docs/NODE-HEALTH.md)
- [异地组网](docs/MESH.md)
- [MCP 服务](docs/MCP.md)
- [发布与打包](docs/RELEASE.md)
- [架构说明](docs/ARCHITECTURE.md)
- [UI 规范](docs/DESIGN.md)
- [路线图（Project Xristina）](docs/ROADMAP.md)

## 开源许可与致谢

- Xrose 采用 **GPL-3.0-or-later** 许可协议，详见 [LICENSE](LICENSE)。
- 界面框架基于 GPUI / GPUI Kit（Apache-2.0）；`sing-box`、`Xray-core`、`EasyTier`、`Tailscale` 及预置规则集适用各自的开源许可证。
