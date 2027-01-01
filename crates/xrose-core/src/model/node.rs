use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{OpenConnectOptions, OpenVpnOptions};
use crate::util::new_id;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    Vmess,
    #[default]
    Vless,
    Trojan,
    Anytls,
    Shadowsocks,
    Hysteria2,
    Hysteria,
    Tuic,
    Shadowtls,
    Naive,
    Ssh,
    Snell,
    Masque,
    Socks,
    Http,
    Wireguard,
    Openvpn,
    Openconnect,
    Chain,
}

impl Protocol {
    pub fn all() -> [Protocol; 18] {
        [
            Protocol::Vmess,
            Protocol::Vless,
            Protocol::Trojan,
            Protocol::Anytls,
            Protocol::Shadowsocks,
            Protocol::Hysteria2,
            Protocol::Hysteria,
            Protocol::Tuic,
            Protocol::Shadowtls,
            Protocol::Naive,
            Protocol::Ssh,
            Protocol::Snell,
            Protocol::Masque,
            Protocol::Socks,
            Protocol::Http,
            Protocol::Wireguard,
            Protocol::Openvpn,
            Protocol::Openconnect,
        ]
    }

    pub fn manual() -> [Protocol; 18] {
        Self::all()
    }

    /// Whether the protocol carries credentials derived from a UUID.
    pub fn needs_uuid(&self) -> bool {
        matches!(self, Protocol::Vmess | Protocol::Vless | Protocol::Tuic)
    }

    /// Whether the protocol is a plain proxy (no TLS / v2ray transport).
    pub fn is_plain_proxy(&self) -> bool {
        matches!(
            self,
            Protocol::Socks | Protocol::Http | Protocol::Shadowsocks
        )
    }

    /// Whether sing-box compiles nodes of this protocol under `endpoints` instead of `outbounds`.
    pub fn is_singbox_endpoint(&self) -> bool {
        matches!(
            self,
            Self::Wireguard | Self::Openvpn | Self::Openconnect | Self::Masque
        )
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Protocol::Vmess => "vmess",
            Protocol::Vless => "vless",
            Protocol::Trojan => "trojan",
            Protocol::Anytls => "anytls",
            Protocol::Shadowsocks => "ss",
            Protocol::Hysteria2 => "hysteria2",
            Protocol::Hysteria => "hysteria",
            Protocol::Tuic => "tuic",
            Protocol::Shadowtls => "shadowtls",
            Protocol::Naive => "naive",
            Protocol::Ssh => "ssh",
            Protocol::Snell => "snell",
            Protocol::Masque => "masque",
            Protocol::Socks => "socks",
            Protocol::Http => "http",
            Protocol::Wireguard => "wireguard",
            Protocol::Openvpn => "openvpn",
            Protocol::Openconnect => "openconnect",
            Protocol::Chain => "chain",
        }
    }
    pub fn display_name(&self) -> &'static str {
        match self {
            Protocol::Vmess => "VMess",
            Protocol::Vless => "VLESS",
            Protocol::Trojan => "Trojan",
            Protocol::Anytls => "AnyTLS",
            Protocol::Shadowsocks => "Shadowsocks",
            Protocol::Hysteria2 => "Hysteria2",
            Protocol::Hysteria => "Hysteria",
            Protocol::Tuic => "TUIC",
            Protocol::Shadowtls => "ShadowTLS",
            Protocol::Naive => "NaiveProxy",
            Protocol::Ssh => "SSH",
            Protocol::Snell => "Snell",
            Protocol::Masque => "MASQUE",
            Protocol::Socks => "SOCKS",
            Protocol::Http => "HTTP",
            Protocol::Wireguard => "WireGuard",
            Protocol::Openvpn => "OpenVPN",
            Protocol::Openconnect => "OpenConnect",
            Protocol::Chain => "Chain",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "vmess" => Some(Protocol::Vmess),
            "vless" => Some(Protocol::Vless),
            "trojan" => Some(Protocol::Trojan),
            "anytls" => Some(Protocol::Anytls),
            "ss" | "shadowsocks" => Some(Protocol::Shadowsocks),
            "hysteria2" | "hy2" => Some(Protocol::Hysteria2),
            "hysteria" | "hy1" | "hysteria1" => Some(Protocol::Hysteria),
            "tuic" => Some(Protocol::Tuic),
            "shadowtls" | "shadow-tls" => Some(Protocol::Shadowtls),
            "naive" | "naiveproxy" => Some(Protocol::Naive),
            "ssh" => Some(Protocol::Ssh),
            "snell" => Some(Protocol::Snell),
            "masque" | "masque-client" | "masque_client" => Some(Protocol::Masque),
            "socks" | "socks5" => Some(Protocol::Socks),
            "http" | "https" => Some(Protocol::Http),
            "wireguard" | "wg" => Some(Protocol::Wireguard),
            "openvpn" | "openvpn-client" => Some(Protocol::Openvpn),
            "openconnect" => Some(Protocol::Openconnect),
            "chain" => Some(Protocol::Chain),
            _ => None,
        }
    }
    pub fn supported_by(&self, core: crate::model::CoreKind) -> bool {
        let caps = core.capabilities();
        match self {
            Protocol::Openvpn => caps.openvpn,
            Protocol::Openconnect => caps.openconnect,
            Protocol::Wireguard => caps.wireguard,
            Protocol::Anytls => caps.anytls,
            Protocol::Tuic
            | Protocol::Shadowtls
            | Protocol::Naive
            | Protocol::Ssh
            | Protocol::Snell
            | Protocol::Hysteria
            | Protocol::Masque => caps.singbox_only_protocols,
            _ => true,
        }
    }
    pub fn is_vpn(&self) -> bool {
        matches!(self, Self::Openvpn | Self::Openconnect)
    }

    /// Whether this protocol can forward UDP datagrams at all.
    pub fn supports_udp_relay(&self) -> bool {
        !matches!(self, Self::Http | Self::Ssh | Self::Chain)
    }

    pub fn default_port(&self) -> u16 {
        match self {
            Protocol::Http => 80,
            Protocol::Socks => 1080,
            Protocol::Wireguard => 51820,
            Protocol::Openvpn => 1194,
            Protocol::Ssh => 22,
            _ => 443,
        }
    }
}

impl std::fmt::Display for Protocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Network {
    #[default]
    Tcp,
    Udp,
    TcpUdp,
}

impl Network {
    pub fn as_str(&self) -> &'static str {
        match self {
            Network::Tcp => "tcp",
            Network::Udp => "udp",
            Network::TcpUdp => "tcp,udp",
        }
    }
}

/// Effective UDP forwarding capability of a concrete outbound node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UdpRelayCapability {
    /// Node can forward UDP datagrams.
    Enabled,
    /// Protocol supports UDP, but UDP forwarding is disabled on this node.
    Disabled,
    /// Protocol only supports TCP (for example HTTP or SSH).
    ProtocolUnsupported,
    /// NaiveProxy requires UDP over TCP (`udp_over_tcp`) to relay UDP.
    RequiresUdpOverTcp,
    /// Bare ShadowTLS without an inner protocol cannot relay UDP.
    RequiresInnerProtocol,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct RealityOptions {
    pub public_key: String,
    #[serde(default)]
    pub short_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spider_x: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mldsa65_verify: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct TlsOptions {
    pub enabled: bool,
    pub server_name: Option<String>,
    pub insecure: bool,
    pub alpn: Vec<String>,
    /// uTLS fingerprint, e.g. `chrome`.
    pub fingerprint: Option<String>,
    pub reality: Option<RealityOptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ech_config: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_pem: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cert_sha256: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MultiplexProtocol {
    #[default]
    Smux,
    Yamux,
    H2mux,
}

impl MultiplexProtocol {
    pub fn all() -> [Self; 3] {
        [Self::Smux, Self::Yamux, Self::H2mux]
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Smux => "smux",
            Self::Yamux => "yamux",
            Self::H2mux => "h2mux",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Smux => "smux",
            Self::Yamux => "yamux",
            Self::H2mux => "h2mux",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "smux" => Some(Self::Smux),
            "yamux" => Some(Self::Yamux),
            "h2mux" => Some(Self::H2mux),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct MultiplexOptions {
    pub enabled: bool,
    pub protocol: MultiplexProtocol,
    /// An explicit zero requests UDP-only multiplexing; absent uses the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_connections: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_streams: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_streams: Option<u32>,
    pub padding: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brutal_up_mbps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brutal_down_mbps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xudp_concurrency: Option<u32>,
}

impl MultiplexOptions {
    pub fn is_default(&self) -> bool {
        !self.enabled
            && self.protocol == MultiplexProtocol::Smux
            && self.max_connections.is_none()
            && self.min_streams.is_none()
            && self.max_streams.is_none()
            && !self.padding
            && self.brutal_up_mbps.is_none()
            && self.brutal_down_mbps.is_none()
            && self.xudp_concurrency.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct FragmentOptions {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packets: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_ms: Option<String>,
    pub record_fragment: bool,
    pub udp_noise: bool,
}

impl FragmentOptions {
    pub fn is_default(&self) -> bool {
        !self.enabled
            && self.packets.is_none()
            && self.length.is_none()
            && self.interval_ms.is_none()
            && !self.record_fragment
            && !self.udp_noise
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShadowtlsInnerProtocol {
    Shadowsocks,
    Vmess,
}

impl ShadowtlsInnerProtocol {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Shadowsocks => "shadowsocks",
            Self::Vmess => "vmess",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "ss" | "shadowsocks" => Some(Self::Shadowsocks),
            "vmess" => Some(Self::Vmess),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct ShadowtlsOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inner_protocol: Option<ShadowtlsInnerProtocol>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inner_method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inner_password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inner_uuid: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct NaiveOptions {
    pub quic: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quic_congestion_control: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub insecure_concurrency: Option<u32>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra_headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct SshOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_key_passphrase: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_key: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_key_algorithms: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_version: Option<String>,
}

fn default_snell_version() -> u8 {
    4
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SnellOptions {
    #[serde(default = "default_snell_version")]
    pub version: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub obfs_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub obfs_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

impl Default for SnellOptions {
    fn default() -> Self {
        Self {
            version: default_snell_version(),
            obfs_mode: None,
            obfs_host: None,
            mode: None,
        }
    }
}

fn default_masque_mtu() -> u16 {
    1360
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct MasqueOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u8>,
    pub disable_version_fallback: bool,
    #[serde(default = "default_masque_mtu")]
    pub mtu: u16,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
}

impl Default for MasqueOptions {
    fn default() -> Self {
        Self {
            path: None,
            version: None,
            disable_version_fallback: false,
            mtu: default_masque_mtu(),
            headers: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum XhttpMode {
    #[default]
    Auto,
    #[serde(rename = "packet-up", alias = "packet_up")]
    PacketUp,
    #[serde(rename = "stream-up", alias = "stream_up")]
    StreamUp,
    #[serde(rename = "stream-one", alias = "stream_one")]
    StreamOne,
}

impl XhttpMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::PacketUp => "packet-up",
            Self::StreamUp => "stream-up",
            Self::StreamOne => "stream-one",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Some(Self::Auto),
            "packet-up" | "packet_up" => Some(Self::PacketUp),
            "stream-up" | "stream_up" => Some(Self::StreamUp),
            "stream-one" | "stream_one" => Some(Self::StreamOne),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Transport {
    #[default]
    Tcp,
    WebSocket {
        #[serde(default = "default_ws_path")]
        path: String,
        #[serde(default)]
        host: Option<String>,
        #[serde(default)]
        headers: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_early_data: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        early_data_header_name: Option<String>,
    },
    Grpc {
        #[serde(default)]
        service_name: String,
    },
    Http2 {
        #[serde(default = "default_ws_path")]
        path: String,
        #[serde(default)]
        host: Option<String>,
    },
    HttpUpgrade {
        #[serde(default = "default_ws_path")]
        path: String,
        #[serde(default)]
        host: Option<String>,
    },
    Xhttp {
        #[serde(default = "default_ws_path")]
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        #[serde(default)]
        mode: XhttpMode,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        extra: Option<serde_json::Value>,
    },
    Quic,
    Kcp {
        #[serde(default)]
        seed: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        header_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        header_domain: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mtu: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tti: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uplink_capacity: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        downlink_capacity: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        congestion: Option<bool>,
    },
}

fn default_ws_path() -> String {
    "/".into()
}

impl Transport {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Transport::Tcp => "tcp",
            Transport::WebSocket { .. } => "ws",
            Transport::Grpc { .. } => "grpc",
            Transport::Http2 { .. } => "h2",
            Transport::HttpUpgrade { .. } => "httpupgrade",
            Transport::Xhttp { .. } => "xhttp",
            Transport::Quic => "quic",
            Transport::Kcp { .. } => "kcp",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Credentials {
    pub uuid: Option<String>,
    pub password: Option<String>,
    pub username: Option<String>,
    pub method: Option<String>,
    pub flow: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vless_encryption: Option<String>,
    pub alter_id: u32,
    pub plugin: Option<String>,
    pub plugin_opts: Option<String>,
    pub obfs: Option<String>,
    pub obfs_password: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub server_ports: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hop_interval_secs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub up_mbps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub down_mbps: Option<u32>,
    pub congestion_control: Option<String>,
    pub udp_relay_mode: Option<String>,
    pub wireguard: Option<WireguardOptions>,
    pub anytls: Option<AnytlsOptions>,
    pub openvpn: Option<OpenVpnOptions>,
    pub openconnect: Option<OpenConnectOptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadowtls: Option<ShadowtlsOptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub naive: Option<NaiveOptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<SshOptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snell: Option<SnellOptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub masque: Option<MasqueOptions>,
}

impl Credentials {
    pub fn has_vless_encryption(&self) -> bool {
        self.vless_encryption.as_deref().is_some_and(|s| {
            let trimmed = s.trim();
            !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("none")
        })
    }

    pub fn normalize_port_hop(raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some((a, b)) = trimmed.split_once('-').or_else(|| trimmed.split_once(':')) {
            let start = a.trim().parse::<u16>().ok()?;
            let end = b.trim().parse::<u16>().ok()?;
            if start == 0 || end == 0 || start > end {
                return None;
            }
            Some(format!("{start}:{end}"))
        } else {
            let port = trimmed.parse::<u16>().ok()?;
            if port == 0 {
                return None;
            }
            Some(port.to_string())
        }
    }

    /// Hash of the secret material, used for de-duplication without leaking it.
    pub fn secret_fingerprint(&self) -> String {
        let mut secret = String::new();
        for v in [
            &self.uuid,
            &self.password,
            &self.username,
            &self.method,
            &self.vless_encryption,
            &self.obfs,
        ]
        .into_iter()
        .flatten()
        {
            secret.push_str(v);
        }
        if let Some(wg) = &self.wireguard {
            secret.push_str(&serde_json::to_string(wg).unwrap_or_default());
        }
        if let Some(options) = &self.openvpn {
            secret.push_str(&serde_json::to_string(options).unwrap_or_default());
        }
        if let Some(options) = &self.openconnect {
            secret.push_str(&serde_json::to_string(options).unwrap_or_default());
        }
        if let Some(options) = &self.shadowtls {
            secret.push_str(&serde_json::to_string(options).unwrap_or_default());
        }
        if let Some(options) = &self.naive {
            secret.push_str(&serde_json::to_string(options).unwrap_or_default());
        }
        if let Some(options) = &self.ssh {
            secret.push_str(&serde_json::to_string(options).unwrap_or_default());
        }
        if let Some(options) = &self.snell {
            secret.push_str(&serde_json::to_string(options).unwrap_or_default());
        }
        if let Some(options) = &self.masque {
            secret.push_str(&serde_json::to_string(options).unwrap_or_default());
        }
        crate::util::sha256_bytes(secret.as_bytes())[..16].to_string()
    }
}

/// One remote peer per proxy node. Keys remain in the encrypted credential payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct WireguardOptions {
    pub private_key: String,
    pub public_key: String,
    pub pre_shared_key: String,
    pub addresses: Vec<String>,
    pub allowed_ips: Vec<String>,
    pub mtu: u16,
    pub reserved: [u8; 3],
}
impl Default for WireguardOptions {
    fn default() -> Self {
        Self {
            private_key: String::new(),
            public_key: String::new(),
            pre_shared_key: String::new(),
            addresses: Vec::new(),
            allowed_ips: vec!["0.0.0.0/0".into(), "::/0".into()],
            mtu: 1408,
            reserved: [0; 3],
        }
    }
}
impl WireguardOptions {
    pub fn validate(&self) -> crate::Result<()> {
        for (label, key, required) in [
            ("私钥", &self.private_key, true),
            ("公钥", &self.public_key, true),
            ("预共享密钥", &self.pre_shared_key, false),
        ] {
            if key.is_empty() && !required {
                continue;
            }
            if crate::util::decode_base64_any(key).is_none_or(|bytes| bytes.len() != 32) {
                return Err(crate::Error::config(format!(
                    "WireGuard {label}必须是 32 字节的 Base64 密钥"
                )));
            }
        }
        if self.addresses.is_empty() || self.allowed_ips.is_empty() {
            return Err(crate::Error::config("请填写 WireGuard 本地地址和允许网段"));
        }
        for address in self.addresses.iter().chain(&self.allowed_ips) {
            if address.parse::<ipnet::IpNet>().is_err() {
                return Err(crate::Error::config(
                    "WireGuard 地址和网段必须使用 IP/前缀格式",
                ));
            }
        }
        if self.mtu < 1280 {
            return Err(crate::Error::config("WireGuard MTU 必须在 1280–65535 之间"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct AnytlsOptions {
    pub idle_session_check_interval: Option<String>,
    pub idle_session_timeout: Option<String>,
    pub min_idle_session: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum NodeSource {
    #[default]
    Manual,
    Subscription,
    Import,
}

/// One ordered hop in a composite proxy chain (`entry -> ... -> landing`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum ChainHop {
    Node(String),
    Group(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Node {
    pub id: String,
    pub name: String,
    pub protocol: Protocol,
    pub server: String,
    pub port: u16,
    #[serde(default)]
    pub credentials: Credentials,
    #[serde(default)]
    pub tls: TlsOptions,
    #[serde(default)]
    pub transport: Transport,
    #[serde(default, skip_serializing_if = "MultiplexOptions::is_default")]
    pub multiplex: MultiplexOptions,
    #[serde(default, skip_serializing_if = "FragmentOptions::is_default")]
    pub fragment: FragmentOptions,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub udp: bool,
    #[serde(default)]
    pub udp_over_tcp: bool,
    #[serde(default)]
    pub subscription_id: Option<String>,
    #[serde(default)]
    pub source: NodeSource,
    #[serde(default)]
    pub sort: i64,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Ordered hops `[entry, ..., exit]` for `Protocol::Chain` nodes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chain_hops: Vec<ChainHop>,
}

impl Node {
    pub fn new(
        name: impl Into<String>,
        protocol: Protocol,
        server: impl Into<String>,
        port: u16,
    ) -> Self {
        Self {
            id: new_id("node"),
            name: name.into(),
            protocol,
            server: server.into(),
            port,
            credentials: Credentials::default(),
            tls: TlsOptions::default(),
            transport: Transport::default(),
            multiplex: MultiplexOptions::default(),
            fragment: FragmentOptions::default(),
            enabled: true,
            udp: protocol.supports_udp_relay(),
            udp_over_tcp: false,
            subscription_id: None,
            source: NodeSource::Manual,
            sort: 0,
            tags: Vec::new(),
            chain_hops: Vec::new(),
        }
    }

    pub fn new_chain(name: impl Into<String>, hops: Vec<ChainHop>) -> Self {
        Self {
            id: new_id("chain"),
            name: name.into(),
            protocol: Protocol::Chain,
            server: String::new(),
            port: 0,
            credentials: Credentials::default(),
            tls: TlsOptions::default(),
            transport: Transport::default(),
            multiplex: MultiplexOptions::default(),
            fragment: FragmentOptions::default(),
            enabled: true,
            udp: true,
            udp_over_tcp: false,
            subscription_id: None,
            source: NodeSource::Manual,
            sort: 0,
            tags: Vec::new(),
            chain_hops: hops,
        }
    }

    pub fn is_chain(&self) -> bool {
        self.protocol == Protocol::Chain
    }

    /// Effective transport label for display (accounts for protocols with fixed
    /// underlying transports such as TUIC/Hysteria2 over QUIC or WireGuard over UDP).
    pub fn transport_label(&self) -> &'static str {
        match self.protocol {
            Protocol::Tuic | Protocol::Hysteria2 | Protocol::Hysteria => "quic",
            Protocol::Masque => match self.credentials.masque.as_ref().and_then(|m| m.version) {
                Some(1 | 2) => "tls",
                _ => "quic",
            },
            Protocol::Naive => {
                if self.credentials.naive.as_ref().is_some_and(|n| n.quic) {
                    "quic"
                } else {
                    "h2"
                }
            }
            Protocol::Shadowtls => "tls",
            Protocol::Ssh => "ssh",
            Protocol::Snell => "tcp",
            Protocol::Wireguard => "udp",
            Protocol::Openvpn => {
                let raw = self
                    .credentials
                    .openvpn
                    .as_ref()
                    .map(|o| o.transport.as_str())
                    .unwrap_or("udp");
                if raw.to_ascii_lowercase().starts_with("tcp") {
                    "tcp"
                } else {
                    "udp"
                }
            }
            Protocol::Openconnect => "tls",
            Protocol::Chain => "chain",
            _ => self.transport.kind_name(),
        }
    }

    /// Whether dialing this node itself requires UDP/QUIC transport from its upstream hop.
    pub fn uses_udp_transport(&self) -> bool {
        matches!(self.transport_label(), "quic" | "udp" | "kcp")
    }

    /// Effective UDP forwarding capability of this concrete outbound node.
    pub fn udp_relay_capability(&self) -> UdpRelayCapability {
        match self.protocol {
            Protocol::Http | Protocol::Ssh => UdpRelayCapability::ProtocolUnsupported,
            Protocol::Naive => {
                if !self.udp {
                    UdpRelayCapability::Disabled
                } else if !self.udp_over_tcp {
                    UdpRelayCapability::RequiresUdpOverTcp
                } else {
                    UdpRelayCapability::Enabled
                }
            }
            Protocol::Shadowtls => {
                if self
                    .credentials
                    .shadowtls
                    .as_ref()
                    .is_none_or(|s| s.inner_protocol.is_none())
                {
                    UdpRelayCapability::RequiresInnerProtocol
                } else if !self.udp {
                    UdpRelayCapability::Disabled
                } else {
                    UdpRelayCapability::Enabled
                }
            }
            _ => {
                if self.udp {
                    UdpRelayCapability::Enabled
                } else {
                    UdpRelayCapability::Disabled
                }
            }
        }
    }

    /// Whether this concrete outbound can forward a UDP datagram to its destination.
    pub fn can_relay_udp(&self) -> bool {
        self.udp_relay_capability() == UdpRelayCapability::Enabled
    }

    /// Whether relaying UDP through this hop requires UDP from its preceding hop.
    ///
    /// Protocols with UDP/QUIC transports always require upstream UDP, and native
    /// SOCKS5 UDP ASSOCIATE (without UoT) sends UDP datagrams to the SOCKS server's
    /// UDP relay port rather than encapsulating them inside TCP.
    pub fn requires_upstream_udp_for_udp_relay(&self) -> bool {
        self.uses_udp_transport() || (self.protocol == Protocol::Socks && !self.udp_over_tcp)
    }

    pub fn fingerprint(&self) -> String {
        if self.is_chain() {
            let hops: Vec<String> = self
                .chain_hops
                .iter()
                .map(|hop| match hop {
                    ChainHop::Node(id) => format!("n:{id}"),
                    ChainHop::Group(id) => format!("g:{id}"),
                })
                .collect();
            return format!("chain|{}|{}", self.id, hops.join(">"));
        }
        format!(
            "{}|{}|{}|{}|{}|{}",
            self.protocol.as_str(),
            self.server.to_ascii_lowercase(),
            self.port,
            self.credentials.username.as_deref().unwrap_or(""),
            self.credentials.method.as_deref().unwrap_or(""),
            self.credentials.secret_fingerprint()
        )
    }

    pub fn endpoint(&self) -> String {
        if self.is_chain() {
            return String::new();
        }
        crate::util::host_port(&self.server, self.port)
    }

    pub fn is_mesh_gateway(&self) -> bool {
        self.id.starts_with("mesh-exit-") && self.tags.iter().any(|t| t == "mesh-exit")
    }

    pub fn outbound_tag(&self) -> String {
        format!("node-{}", self.id)
    }

    pub fn usable_with(&self, core: crate::model::CoreKind) -> bool {
        if self.is_chain() {
            return self.enabled && self.chain_hops.len() >= 2;
        }
        if !self.enabled
            || !self.protocol.supported_by(core)
            || self.server.is_empty()
            || self.port == 0
        {
            return false;
        }
        let caps = core.capabilities();
        if !caps.xhttp_transport && matches!(self.transport, Transport::Xhttp { .. }) {
            return false;
        }
        if !caps.kcp_transport && matches!(self.transport, Transport::Kcp { .. }) {
            return false;
        }
        if !caps.vless_encryption
            && self.protocol == Protocol::Vless
            && self.credentials.has_vless_encryption()
        {
            return false;
        }
        true
    }
}

/// Transport selector used by the manual "add node" form. It mirrors
/// [`Transport`] without its payload, so the UI can show a stable list before
/// any path/host/service name has been typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TransportKind {
    #[default]
    Tcp,
    WebSocket,
    Grpc,
    Http2,
    HttpUpgrade,
    Xhttp,
    Quic,
    Kcp,
}

impl TransportKind {
    pub fn all() -> [TransportKind; 7] {
        [
            TransportKind::Tcp,
            TransportKind::WebSocket,
            TransportKind::Grpc,
            TransportKind::Http2,
            TransportKind::HttpUpgrade,
            TransportKind::Xhttp,
            TransportKind::Kcp,
        ]
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            TransportKind::Tcp => "tcp",
            TransportKind::WebSocket => "ws",
            TransportKind::Grpc => "grpc",
            TransportKind::Http2 => "h2",
            TransportKind::HttpUpgrade => "httpupgrade",
            TransportKind::Xhttp => "xhttp",
            TransportKind::Quic => "quic",
            TransportKind::Kcp => "kcp",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            TransportKind::Tcp => "TCP",
            TransportKind::WebSocket => "WebSocket",
            TransportKind::Grpc => "gRPC",
            TransportKind::Http2 => "HTTP/2",
            TransportKind::HttpUpgrade => "HTTPUpgrade",
            TransportKind::Xhttp => "XHTTP",
            TransportKind::Quic => "QUIC",
            TransportKind::Kcp => "mKCP",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "tcp" | "" => Some(TransportKind::Tcp),
            "ws" | "websocket" => Some(TransportKind::WebSocket),
            "grpc" => Some(TransportKind::Grpc),
            "h2" | "http" | "http2" => Some(TransportKind::Http2),
            "httpupgrade" | "http-upgrade" => Some(TransportKind::HttpUpgrade),
            "xhttp" | "splithttp" | "split-http" => Some(TransportKind::Xhttp),
            "quic" => Some(TransportKind::Quic),
            "kcp" | "mkcp" => Some(TransportKind::Kcp),
            _ => None,
        }
    }

    pub fn from_transport(transport: &Transport) -> Self {
        match transport {
            Transport::Tcp => TransportKind::Tcp,
            Transport::WebSocket { .. } => TransportKind::WebSocket,
            Transport::Grpc { .. } => TransportKind::Grpc,
            Transport::Http2 { .. } => TransportKind::Http2,
            Transport::HttpUpgrade { .. } => TransportKind::HttpUpgrade,
            Transport::Xhttp { .. } => TransportKind::Xhttp,
            Transport::Quic => TransportKind::Quic,
            Transport::Kcp { .. } => TransportKind::Kcp,
        }
    }
}

/// Flat, serde-friendly description of a node entered by hand.
///
/// The form, the CLI and the tests all speak this type; [`NodeDraft::into_node`]
/// is the single place that validates the combination and turns it into a
/// core-agnostic [`Node`]. Validation messages are Chinese and actionable
/// because the UI renders them verbatim.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct NodeDraft {
    pub name: String,
    pub protocol: Protocol,
    pub server: String,
    pub port: u16,
    pub uuid: String,
    pub password: String,
    pub username: String,
    /// Shadowsocks / VMess cipher, e.g. `aes-256-gcm` or `auto`.
    pub method: String,
    pub alter_id: String,
    pub plugin: String,
    pub plugin_opts: String,
    pub obfs: String,
    pub obfs_password: String,
    pub server_ports: String,
    pub hop_interval_secs: String,
    pub up_mbps: String,
    pub down_mbps: String,
    pub congestion_control: String,
    pub udp_relay_mode: String,
    pub anytls_idle_check: String,
    pub anytls_idle_timeout: String,
    pub anytls_min_idle: String,
    /// VLESS flow, e.g. `xtls-rprx-vision`.
    pub flow: String,
    /// VLESS client encryption string (`none` or `mlkem768x25519plus...`).
    pub vless_encryption: String,
    pub tls_enabled: bool,
    pub sni: String,
    /// Comma or whitespace separated ALPN list.
    pub alpn: String,
    pub fingerprint: String,
    pub insecure: bool,
    pub tls_ech_config: String,
    pub tls_ca_pem: String,
    pub tls_cert_sha256: String,
    pub reality_public_key: String,
    pub reality_short_id: String,
    pub reality_spider_x: String,
    pub reality_mldsa65_verify: String,
    pub transport: TransportKind,
    pub xhttp_mode: XhttpMode,
    pub transport_path: String,
    pub transport_host: String,
    pub transport_service_name: String,
    pub ws_max_early_data: String,
    pub ws_early_data_header: String,
    pub mux_enabled: bool,
    pub mux_protocol: MultiplexProtocol,
    pub mux_max_connections: String,
    pub mux_min_streams: String,
    pub mux_max_streams: String,
    pub mux_padding: bool,
    pub mux_brutal_up_mbps: String,
    pub mux_brutal_down_mbps: String,
    pub mux_xudp_concurrency: String,
    pub fragment_enabled: bool,
    pub fragment_packets: String,
    pub fragment_length: String,
    pub fragment_interval_ms: String,
    pub fragment_record: bool,
    pub fragment_udp_noise: bool,
    pub shadowtls_inner_protocol: String,
    pub shadowtls_inner_method: String,
    pub shadowtls_inner_password: String,
    pub shadowtls_inner_uuid: String,
    pub naive_quic: bool,
    pub naive_congestion_control: String,
    pub naive_insecure_concurrency: String,
    pub naive_extra_headers: String,
    pub ssh_private_key: String,
    pub ssh_private_key_passphrase: String,
    pub ssh_host_key: String,
    pub ssh_host_key_algorithms: String,
    pub ssh_client_version: String,
    pub snell_version: u8,
    pub snell_obfs_mode: String,
    pub snell_obfs_host: String,
    pub snell_mode: String,
    pub masque_path: String,
    pub masque_version: String,
    pub masque_disable_version_fallback: bool,
    pub masque_mtu: String,
    pub masque_headers: String,
    pub udp: bool,
    pub udp_over_tcp: bool,
    /// Comma separated tags.
    pub tags: String,
    pub kcp_header_type: String,
    pub kcp_header_domain: String,
    pub kcp_mtu: String,
    pub kcp_tti: String,
    pub kcp_uplink_capacity: String,
    pub kcp_downlink_capacity: String,
    pub kcp_congestion: bool,
    pub kcp_seed: String,
    pub wireguard_private_key: String,
    pub wireguard_public_key: String,
    pub wireguard_pre_shared_key: String,
    pub wireguard_addresses: String,
    pub wireguard_allowed_ips: String,
    pub wireguard_mtu: String,
    pub wireguard_reserved: String,
    pub openvpn: OpenVpnOptions,
    pub openconnect: OpenConnectOptions,
}

impl Default for NodeDraft {
    fn default() -> Self {
        Self {
            name: String::new(),
            protocol: Protocol::Vless,
            server: String::new(),
            port: 443,
            uuid: String::new(),
            password: String::new(),
            username: String::new(),
            method: String::new(),
            alter_id: "0".into(),
            plugin: String::new(),
            plugin_opts: String::new(),
            obfs: String::new(),
            obfs_password: String::new(),
            server_ports: String::new(),
            hop_interval_secs: String::new(),
            up_mbps: String::new(),
            down_mbps: String::new(),
            congestion_control: String::new(),
            udp_relay_mode: String::new(),
            anytls_idle_check: String::new(),
            anytls_idle_timeout: String::new(),
            anytls_min_idle: String::new(),
            flow: String::new(),
            vless_encryption: String::new(),
            tls_enabled: true,
            sni: String::new(),
            alpn: String::new(),
            fingerprint: String::new(),
            insecure: false,
            tls_ech_config: String::new(),
            tls_ca_pem: String::new(),
            tls_cert_sha256: String::new(),
            reality_public_key: String::new(),
            reality_short_id: String::new(),
            reality_spider_x: String::new(),
            reality_mldsa65_verify: String::new(),
            transport: TransportKind::Tcp,
            xhttp_mode: XhttpMode::Auto,
            transport_path: "/".into(),
            transport_host: String::new(),
            transport_service_name: String::new(),
            ws_max_early_data: String::new(),
            ws_early_data_header: String::new(),
            mux_enabled: false,
            mux_protocol: MultiplexProtocol::Smux,
            mux_max_connections: String::new(),
            mux_min_streams: String::new(),
            mux_max_streams: String::new(),
            mux_padding: false,
            mux_brutal_up_mbps: String::new(),
            mux_brutal_down_mbps: String::new(),
            mux_xudp_concurrency: String::new(),
            fragment_enabled: false,
            fragment_packets: String::new(),
            fragment_length: String::new(),
            fragment_interval_ms: String::new(),
            fragment_record: false,
            fragment_udp_noise: false,
            shadowtls_inner_protocol: String::new(),
            shadowtls_inner_method: String::new(),
            shadowtls_inner_password: String::new(),
            shadowtls_inner_uuid: String::new(),
            naive_quic: false,
            naive_congestion_control: String::new(),
            naive_insecure_concurrency: String::new(),
            naive_extra_headers: String::new(),
            ssh_private_key: String::new(),
            ssh_private_key_passphrase: String::new(),
            ssh_host_key: String::new(),
            ssh_host_key_algorithms: String::new(),
            ssh_client_version: String::new(),
            snell_version: 4,
            snell_obfs_mode: String::new(),
            snell_obfs_host: String::new(),
            snell_mode: String::new(),
            masque_path: String::new(),
            masque_version: String::new(),
            masque_disable_version_fallback: false,
            masque_mtu: "1360".into(),
            masque_headers: String::new(),
            udp: true,
            udp_over_tcp: false,
            tags: String::new(),
            kcp_header_type: String::new(),
            kcp_header_domain: String::new(),
            kcp_mtu: String::new(),
            kcp_tti: String::new(),
            kcp_uplink_capacity: String::new(),
            kcp_downlink_capacity: String::new(),
            kcp_congestion: false,
            kcp_seed: String::new(),
            wireguard_private_key: String::new(),
            wireguard_public_key: String::new(),
            wireguard_pre_shared_key: String::new(),
            wireguard_addresses: String::new(),
            wireguard_allowed_ips: "0.0.0.0/0, ::/0".into(),
            wireguard_mtu: "1408".into(),
            wireguard_reserved: "0,0,0".into(),
            openvpn: OpenVpnOptions::default(),
            openconnect: OpenConnectOptions::default(),
        }
    }
}

impl From<&Node> for NodeDraft {
    fn from(node: &Node) -> Self {
        let (path, host, service_name, xhttp_mode, ws_max_early_data, ws_early_data_header) =
            match &node.transport {
                Transport::WebSocket {
                    path,
                    host,
                    max_early_data,
                    early_data_header_name,
                    ..
                } => (
                    path.clone(),
                    host.clone().unwrap_or_default(),
                    String::new(),
                    XhttpMode::default(),
                    max_early_data.map(|v| v.to_string()).unwrap_or_default(),
                    early_data_header_name.clone().unwrap_or_default(),
                ),
                Transport::Http2 { path, host } | Transport::HttpUpgrade { path, host } => (
                    path.clone(),
                    host.clone().unwrap_or_default(),
                    String::new(),
                    XhttpMode::default(),
                    String::new(),
                    String::new(),
                ),
                Transport::Xhttp {
                    path, host, mode, ..
                } => (
                    path.clone(),
                    host.clone().unwrap_or_default(),
                    String::new(),
                    *mode,
                    String::new(),
                    String::new(),
                ),
                Transport::Grpc { service_name } => (
                    "/".into(),
                    String::new(),
                    service_name.clone(),
                    XhttpMode::default(),
                    String::new(),
                    String::new(),
                ),
                _ => (
                    "/".into(),
                    String::new(),
                    String::new(),
                    XhttpMode::default(),
                    String::new(),
                    String::new(),
                ),
            };
        let (
            kcp_seed,
            kcp_header_type,
            kcp_header_domain,
            kcp_mtu,
            kcp_tti,
            kcp_uplink_capacity,
            kcp_downlink_capacity,
            kcp_congestion,
        ) = match &node.transport {
            Transport::Kcp {
                seed,
                header_type,
                header_domain,
                mtu,
                tti,
                uplink_capacity,
                downlink_capacity,
                congestion,
            } => (
                seed.clone().unwrap_or_default(),
                header_type.clone().unwrap_or_default(),
                header_domain.clone().unwrap_or_default(),
                mtu.map(|v| v.to_string()).unwrap_or_default(),
                tti.map(|v| v.to_string()).unwrap_or_default(),
                uplink_capacity.map(|v| v.to_string()).unwrap_or_default(),
                downlink_capacity.map(|v| v.to_string()).unwrap_or_default(),
                congestion.unwrap_or(false),
            ),
            _ => (
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                false,
            ),
        };
        let wg = node.credentials.wireguard.clone().unwrap_or_default();
        let anytls = node.credentials.anytls.clone().unwrap_or_default();
        let st = node.credentials.shadowtls.clone().unwrap_or_default();
        let naive = node.credentials.naive.clone().unwrap_or_default();
        let ssh = node.credentials.ssh.clone().unwrap_or_default();
        let snell = node.credentials.snell.clone().unwrap_or_default();
        let masque = node.credentials.masque.clone().unwrap_or_default();
        Self {
            openvpn: node.credentials.openvpn.clone().unwrap_or_default(),
            openconnect: node.credentials.openconnect.clone().unwrap_or_default(),
            wireguard_private_key: wg.private_key,
            wireguard_public_key: wg.public_key,
            wireguard_pre_shared_key: wg.pre_shared_key,
            wireguard_addresses: wg.addresses.join(", "),
            wireguard_allowed_ips: wg.allowed_ips.join(", "),
            wireguard_mtu: wg.mtu.to_string(),
            wireguard_reserved: wg
                .reserved
                .iter()
                .map(u8::to_string)
                .collect::<Vec<_>>()
                .join(","),
            name: node.name.clone(),
            protocol: node.protocol,
            server: node.server.clone(),
            port: node.port,
            uuid: node.credentials.uuid.clone().unwrap_or_default(),
            password: node.credentials.password.clone().unwrap_or_default(),
            username: node.credentials.username.clone().unwrap_or_default(),
            method: node.credentials.method.clone().unwrap_or_default(),
            alter_id: node.credentials.alter_id.to_string(),
            plugin: node.credentials.plugin.clone().unwrap_or_default(),
            plugin_opts: node.credentials.plugin_opts.clone().unwrap_or_default(),
            obfs: node.credentials.obfs.clone().unwrap_or_default(),
            obfs_password: node.credentials.obfs_password.clone().unwrap_or_default(),
            server_ports: node.credentials.server_ports.join(", "),
            hop_interval_secs: node
                .credentials
                .hop_interval_secs
                .map(|v| v.to_string())
                .unwrap_or_default(),
            up_mbps: node
                .credentials
                .up_mbps
                .map(|v| v.to_string())
                .unwrap_or_default(),
            down_mbps: node
                .credentials
                .down_mbps
                .map(|v| v.to_string())
                .unwrap_or_default(),
            congestion_control: node
                .credentials
                .congestion_control
                .clone()
                .unwrap_or_default(),
            udp_relay_mode: node.credentials.udp_relay_mode.clone().unwrap_or_default(),
            anytls_idle_check: anytls.idle_session_check_interval.unwrap_or_default(),
            anytls_idle_timeout: anytls.idle_session_timeout.unwrap_or_default(),
            anytls_min_idle: anytls
                .min_idle_session
                .map(|v| v.to_string())
                .unwrap_or_default(),
            flow: node.credentials.flow.clone().unwrap_or_default(),
            vless_encryption: node
                .credentials
                .vless_encryption
                .clone()
                .unwrap_or_default(),
            tls_enabled: node.tls.enabled,
            sni: node.tls.server_name.clone().unwrap_or_default(),
            alpn: node.tls.alpn.join(", "),
            fingerprint: node.tls.fingerprint.clone().unwrap_or_default(),
            insecure: node.tls.insecure,
            tls_ech_config: node.tls.ech_config.clone().unwrap_or_default(),
            tls_ca_pem: node.tls.ca_pem.clone().unwrap_or_default(),
            tls_cert_sha256: node.tls.cert_sha256.join(", "),
            reality_public_key: node
                .tls
                .reality
                .as_ref()
                .map(|r| r.public_key.clone())
                .unwrap_or_default(),
            reality_short_id: node
                .tls
                .reality
                .as_ref()
                .map(|r| r.short_id.clone())
                .unwrap_or_default(),
            reality_spider_x: node
                .tls
                .reality
                .as_ref()
                .and_then(|r| r.spider_x.clone())
                .unwrap_or_default(),
            reality_mldsa65_verify: node
                .tls
                .reality
                .as_ref()
                .and_then(|r| r.mldsa65_verify.clone())
                .unwrap_or_default(),
            transport: TransportKind::from_transport(&node.transport),
            xhttp_mode,
            transport_path: path,
            transport_host: host,
            transport_service_name: service_name,
            ws_max_early_data,
            ws_early_data_header,
            mux_enabled: node.multiplex.enabled,
            mux_protocol: node.multiplex.protocol,
            mux_max_connections: node
                .multiplex
                .max_connections
                .map(|v| v.to_string())
                .unwrap_or_default(),
            mux_min_streams: node
                .multiplex
                .min_streams
                .map(|v| v.to_string())
                .unwrap_or_default(),
            mux_max_streams: node
                .multiplex
                .max_streams
                .map(|v| v.to_string())
                .unwrap_or_default(),
            mux_padding: node.multiplex.padding,
            mux_brutal_up_mbps: node
                .multiplex
                .brutal_up_mbps
                .map(|v| v.to_string())
                .unwrap_or_default(),
            mux_brutal_down_mbps: node
                .multiplex
                .brutal_down_mbps
                .map(|v| v.to_string())
                .unwrap_or_default(),
            mux_xudp_concurrency: node
                .multiplex
                .xudp_concurrency
                .map(|v| v.to_string())
                .unwrap_or_default(),
            fragment_enabled: node.fragment.enabled,
            fragment_packets: node.fragment.packets.clone().unwrap_or_default(),
            fragment_length: node.fragment.length.clone().unwrap_or_default(),
            fragment_interval_ms: node.fragment.interval_ms.clone().unwrap_or_default(),
            fragment_record: node.fragment.record_fragment,
            fragment_udp_noise: node.fragment.udp_noise,
            shadowtls_inner_protocol: st
                .inner_protocol
                .map(|p| p.as_str().to_string())
                .unwrap_or_default(),
            shadowtls_inner_method: st.inner_method.unwrap_or_default(),
            shadowtls_inner_password: st.inner_password.unwrap_or_default(),
            shadowtls_inner_uuid: st.inner_uuid.unwrap_or_default(),
            naive_quic: naive.quic,
            naive_congestion_control: naive.quic_congestion_control.unwrap_or_default(),
            naive_insecure_concurrency: naive
                .insecure_concurrency
                .map(|v| v.to_string())
                .unwrap_or_default(),
            naive_extra_headers: format_header_lines(&naive.extra_headers),
            ssh_private_key: ssh.private_key.unwrap_or_default(),
            ssh_private_key_passphrase: ssh.private_key_passphrase.unwrap_or_default(),
            ssh_host_key: ssh.host_key.join("\n"),
            ssh_host_key_algorithms: ssh.host_key_algorithms.join(", "),
            ssh_client_version: ssh.client_version.unwrap_or_default(),
            snell_version: snell.version,
            snell_obfs_mode: snell.obfs_mode.unwrap_or_default(),
            snell_obfs_host: snell.obfs_host.unwrap_or_default(),
            snell_mode: snell.mode.unwrap_or_default(),
            masque_path: masque.path.unwrap_or_default(),
            masque_version: masque.version.map(|v| v.to_string()).unwrap_or_default(),
            masque_disable_version_fallback: masque.disable_version_fallback,
            masque_mtu: masque.mtu.to_string(),
            masque_headers: format_header_lines(&masque.headers),
            udp: node.udp && node.protocol.supports_udp_relay(),
            udp_over_tcp: node.udp_over_tcp,
            tags: node.tags.join(", "),
            kcp_header_type,
            kcp_header_domain,
            kcp_mtu,
            kcp_tti,
            kcp_uplink_capacity,
            kcp_downlink_capacity,
            kcp_congestion,
            kcp_seed,
        }
    }
}

impl NodeDraft {
    pub const VLESS_FLOWS: &[&str] = &["", "xtls-rprx-vision", "xtls-rprx-vision-udp443"];

    /// Updates editable parameters while retaining identity and fields absent from the form.
    pub fn apply(&self, original: &Node) -> crate::Result<Node> {
        let mut node = self.into_node_with_core(None)?;
        node.id = original.id.clone();
        node.enabled = original.enabled;
        node.subscription_id = original.subscription_id.clone();
        node.source = original.source;
        node.sort = original.sort;
        if self.tags == NodeDraft::from(original).tags {
            node.tags = original.tags.clone();
        }
        if node.protocol == original.protocol {
            let mut credentials = original.credentials.clone();
            credentials.uuid = node.credentials.uuid;
            credentials.password = node.credentials.password;
            credentials.username = node.credentials.username;
            credentials.method = node.credentials.method;
            credentials.flow = node.credentials.flow;
            credentials.vless_encryption = node.credentials.vless_encryption;
            credentials.wireguard = node.credentials.wireguard;
            credentials.openvpn = node.credentials.openvpn;
            credentials.openconnect = node.credentials.openconnect;
            match node.protocol {
                Protocol::Vmess => {
                    credentials.alter_id = node.credentials.alter_id;
                }
                Protocol::Shadowsocks => {
                    credentials.plugin = node.credentials.plugin;
                    credentials.plugin_opts = node.credentials.plugin_opts;
                }
                Protocol::Hysteria2 => {
                    credentials.obfs = node.credentials.obfs;
                    credentials.obfs_password = node.credentials.obfs_password;
                    credentials.server_ports = node.credentials.server_ports;
                    credentials.hop_interval_secs = node.credentials.hop_interval_secs;
                    credentials.up_mbps = node.credentials.up_mbps;
                    credentials.down_mbps = node.credentials.down_mbps;
                }
                Protocol::Hysteria => {
                    credentials.obfs = node.credentials.obfs;
                    credentials.server_ports = node.credentials.server_ports;
                    credentials.hop_interval_secs = node.credentials.hop_interval_secs;
                    credentials.up_mbps = node.credentials.up_mbps;
                    credentials.down_mbps = node.credentials.down_mbps;
                }
                Protocol::Tuic => {
                    credentials.congestion_control = node.credentials.congestion_control;
                    credentials.udp_relay_mode = node.credentials.udp_relay_mode;
                }
                Protocol::Anytls => {
                    credentials.anytls = node.credentials.anytls;
                }
                Protocol::Shadowtls => {
                    credentials.shadowtls = node.credentials.shadowtls;
                }
                Protocol::Naive => {
                    credentials.naive = node.credentials.naive;
                }
                Protocol::Ssh => {
                    credentials.ssh = node.credentials.ssh;
                }
                Protocol::Snell => {
                    credentials.snell = node.credentials.snell;
                }
                Protocol::Masque => {
                    credentials.masque = node.credentials.masque;
                }
                _ => {}
            }
            node.credentials = credentials;
            match (&mut node.transport, &original.transport) {
                (
                    Transport::WebSocket { headers, .. },
                    Transport::WebSocket { headers: old, .. },
                ) => {
                    *headers = old.clone();
                }
                (
                    Transport::Xhttp { headers, extra, .. },
                    Transport::Xhttp {
                        headers: old_headers,
                        extra: old_extra,
                        ..
                    },
                ) => {
                    *headers = old_headers.clone();
                    *extra = old_extra.clone();
                }
                (
                    Transport::Kcp { congestion, .. },
                    Transport::Kcp {
                        congestion: old_congestion,
                        ..
                    },
                ) if !self.kcp_congestion => {
                    *congestion = *old_congestion;
                }
                _ => {}
            }
        }
        Ok(node)
    }

    pub fn apply_to(&self, original: &Node, _core: crate::model::CoreKind) -> crate::Result<Node> {
        self.apply(original)
    }

    pub fn into_node(&self, core: crate::model::CoreKind) -> crate::error::Result<Node> {
        self.into_node_with_core(Some(core))
    }

    fn into_node_with_core(
        &self,
        core: Option<crate::model::CoreKind>,
    ) -> crate::error::Result<Node> {
        if self.protocol == Protocol::Chain {
            return Err(crate::error::Error::config("代理链请使用代理链编辑器创建"));
        }
        let server = self.server.trim();
        if server.is_empty() {
            return Err(crate::error::Error::other("服务器地址不能为空"));
        }
        if server.contains("://") || server.contains('/') || server.chars().any(char::is_whitespace)
        {
            return Err(crate::error::Error::other(
                "服务器地址只填主机名或 IP，不要带协议头、路径或空格",
            ));
        }
        let server = server
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(server)
            .to_string();
        if self.port == 0 {
            return Err(crate::error::Error::other("端口必须是 1-65535"));
        }
        let protocol = self.protocol;
        let vless_encryption = none_if_empty(self.vless_encryption.trim());
        let has_vless_encryption = protocol == Protocol::Vless
            && vless_encryption
                .as_deref()
                .is_some_and(|v| !v.eq_ignore_ascii_case("none"));
        if let Some(core) = core {
            if !protocol.supported_by(core) {
                return Err(crate::error::Error::other(format!(
                    "{} 不支持 {}，请切换到 sing-box 后再添加",
                    core.display_name(),
                    protocol.display_name()
                )));
            }
            let caps = core.capabilities();
            if !caps.xhttp_transport && self.transport == TransportKind::Xhttp {
                return Err(crate::error::Error::other(
                    "sing-box 不支持 XHTTP 传输，请切换到 Xray 后再添加",
                ));
            }
            if !caps.kcp_transport && self.transport == TransportKind::Kcp {
                return Err(crate::error::Error::other(
                    "sing-box 不支持 mKCP 传输，请切换到 Xray 后再添加",
                ));
            }
            if !caps.vless_encryption && has_vless_encryption {
                return Err(crate::error::Error::other(
                    "sing-box 不支持 VLESS Encryption，请留空或切换到 Xray",
                ));
            }
        }

        let mut node = Node::new(
            if self.name.trim().is_empty() {
                format!("{}:{}", server, self.port)
            } else {
                self.name.trim().to_string()
            },
            protocol,
            server,
            self.port,
        );
        node.source = NodeSource::Manual;
        node.udp = self.udp && protocol.supports_udp_relay();
        node.udp_over_tcp = self.udp_over_tcp
            && matches!(
                protocol,
                Protocol::Shadowsocks | Protocol::Socks | Protocol::Naive | Protocol::Shadowtls
            );
        node.tags = split_list(&self.tags);

        // --- credentials ------------------------------------------------
        let mut credentials = Credentials::default();
        match protocol {
            Protocol::Vmess | Protocol::Vless => {
                credentials.uuid = Some(self.require_uuid()?);
                if protocol == Protocol::Vmess {
                    credentials.method = none_if_empty(&self.method);
                    credentials.alter_id =
                        parse_optional_u32(&self.alter_id, "AlterID")?.unwrap_or(0);
                } else {
                    let flow = self.flow.trim();
                    if !flow.is_empty() {
                        if !Self::VLESS_FLOWS.contains(&flow) {
                            return Err(crate::error::Error::other(
                                "VLESS flow 支持 xtls-rprx-vision 和 xtls-rprx-vision-udp443，留空表示不使用",
                            ));
                        }
                        credentials.flow = Some(flow.to_string());
                    }
                    credentials.vless_encryption = vless_encryption;
                }
            }
            Protocol::Trojan => {
                credentials.password = Some(self.require_password()?);
            }
            Protocol::Hysteria2 => {
                credentials.password = Some(self.require_password()?);
                credentials.obfs = none_if_empty(&self.obfs);
                credentials.obfs_password = none_if_empty(&self.obfs_password);
                if credentials.obfs_password.is_some() && credentials.obfs.is_none() {
                    credentials.obfs = Some("salamander".into());
                }
                credentials.server_ports = split_list(&self.server_ports)
                    .iter()
                    .filter_map(|p| Credentials::normalize_port_hop(p))
                    .collect();
                credentials.hop_interval_secs =
                    parse_optional_positive_u32(&self.hop_interval_secs, "端口跳跃间隔")?;
                credentials.up_mbps = parse_optional_positive_u32(&self.up_mbps, "上行带宽")?;
                credentials.down_mbps = parse_optional_positive_u32(&self.down_mbps, "下行带宽")?;
            }
            Protocol::Hysteria => {
                let auth = none_if_empty(&self.password);
                let obfs = none_if_empty(&self.obfs).or_else(|| none_if_empty(&self.obfs_password));
                if auth.is_none() && obfs.is_none() {
                    return Err(crate::error::Error::other(
                        "Hysteria v1 需要填写认证密钥或混淆密钥",
                    ));
                }
                credentials.password = auth;
                credentials.obfs = obfs;
                credentials.server_ports = split_list(&self.server_ports)
                    .iter()
                    .filter_map(|p| Credentials::normalize_port_hop(p))
                    .collect();
                credentials.hop_interval_secs =
                    parse_optional_positive_u32(&self.hop_interval_secs, "端口跳跃间隔")?;
                credentials.up_mbps =
                    parse_optional_positive_u32(&self.up_mbps, "上行带宽")?.or(Some(100));
                credentials.down_mbps =
                    parse_optional_positive_u32(&self.down_mbps, "下行带宽")?.or(Some(100));
            }
            Protocol::Anytls => {
                credentials.password = Some(self.require_password()?);
                let idle_check = none_if_empty(&self.anytls_idle_check);
                let idle_timeout = none_if_empty(&self.anytls_idle_timeout);
                let min_idle =
                    parse_optional_positive_u32(&self.anytls_min_idle, "AnyTLS 最小空闲会话")?;
                if idle_check.is_some() || idle_timeout.is_some() || min_idle.is_some() {
                    credentials.anytls = Some(AnytlsOptions {
                        idle_session_check_interval: idle_check,
                        idle_session_timeout: idle_timeout,
                        min_idle_session: min_idle,
                    });
                }
            }
            Protocol::Shadowsocks => {
                let method = self.method.trim();
                if method.is_empty() {
                    return Err(crate::error::Error::other(
                        "Shadowsocks 需要填写加密方式，例如 aes-256-gcm",
                    ));
                }
                credentials.method = Some(method.to_string());
                credentials.password = Some(self.require_password()?);
                credentials.plugin = none_if_empty(&self.plugin);
                credentials.plugin_opts = none_if_empty(&self.plugin_opts);
            }
            Protocol::Tuic => {
                credentials.uuid = Some(self.require_uuid()?);
                credentials.password = Some(self.require_password()?);
                credentials.congestion_control = none_if_empty(&self.congestion_control);
                credentials.udp_relay_mode = none_if_empty(&self.udp_relay_mode);
            }
            Protocol::Shadowtls => {
                credentials.password = Some(self.require_password()?);
                let raw_inner = self.shadowtls_inner_protocol.trim();
                let inner_protocol =
                    if raw_inner.is_empty() || raw_inner.eq_ignore_ascii_case("none") {
                        None
                    } else {
                        Some(ShadowtlsInnerProtocol::parse(raw_inner).ok_or_else(|| {
                            crate::error::Error::other(
                                "ShadowTLS 内层协议只支持留空、Shadowsocks 或 VMess",
                            )
                        })?)
                    };
                let (inner_method, inner_password, inner_uuid) = match inner_protocol {
                    None => (None, None, None),
                    Some(ShadowtlsInnerProtocol::Shadowsocks) => {
                        let method =
                            none_if_empty(&self.shadowtls_inner_method).ok_or_else(|| {
                                crate::error::Error::other(
                                    "ShadowTLS 内层 Shadowsocks 需要填写加密方式",
                                )
                            })?;
                        let pass =
                            none_if_empty(&self.shadowtls_inner_password).ok_or_else(|| {
                                crate::error::Error::other(
                                    "ShadowTLS 内层 Shadowsocks 需要填写密码",
                                )
                            })?;
                        (Some(method), Some(pass), None)
                    }
                    Some(ShadowtlsInnerProtocol::Vmess) => {
                        let raw_uuid = self.shadowtls_inner_uuid.trim();
                        if raw_uuid.is_empty() || uuid::Uuid::parse_str(raw_uuid).is_err() {
                            return Err(crate::error::Error::other(
                                "ShadowTLS 内层 VMess 需要填写有效的 UUID",
                            ));
                        }
                        (
                            none_if_empty(&self.shadowtls_inner_method),
                            None,
                            Some(raw_uuid.to_string()),
                        )
                    }
                };
                credentials.shadowtls = Some(ShadowtlsOptions {
                    inner_protocol,
                    inner_method,
                    inner_password,
                    inner_uuid,
                });
            }
            Protocol::Naive => {
                let username = self.username.trim();
                let password = self.password.trim();
                if username.is_empty() || password.is_empty() {
                    return Err(crate::error::Error::other(
                        "NaiveProxy 需要填写用户名和密码",
                    ));
                }
                credentials.username = Some(username.to_string());
                credentials.password = Some(password.to_string());
                credentials.naive = Some(NaiveOptions {
                    quic: self.naive_quic,
                    quic_congestion_control: none_if_empty(&self.naive_congestion_control),
                    insecure_concurrency: parse_optional_positive_u32(
                        &self.naive_insecure_concurrency,
                        "NaiveProxy 并发连接数",
                    )?,
                    extra_headers: parse_header_lines(&self.naive_extra_headers),
                });
            }
            Protocol::Ssh => {
                let username = none_if_empty(&self.username).unwrap_or_else(|| "root".into());
                let password = none_if_empty(&self.password);
                let private_key = none_if_empty(self.ssh_private_key.trim());
                if password.is_none() && private_key.is_none() {
                    return Err(crate::error::Error::other("SSH 需要填写密码或私钥"));
                }
                credentials.username = Some(username);
                credentials.password = password;
                credentials.ssh = Some(SshOptions {
                    private_key,
                    private_key_passphrase: none_if_empty(&self.ssh_private_key_passphrase),
                    host_key: split_lines_or_commas(&self.ssh_host_key),
                    host_key_algorithms: split_list(&self.ssh_host_key_algorithms),
                    client_version: none_if_empty(&self.ssh_client_version),
                });
            }
            Protocol::Snell => {
                if !matches!(self.snell_version, 4 | 6) {
                    return Err(crate::error::Error::other("Snell 版本只支持 v4 或 v6"));
                }
                credentials.password = Some(self.require_password()?);
                credentials.snell = Some(SnellOptions {
                    version: self.snell_version,
                    obfs_mode: none_if_empty(&self.snell_obfs_mode)
                        .filter(|m| !m.eq_ignore_ascii_case("none")),
                    obfs_host: none_if_empty(&self.snell_obfs_host),
                    mode: none_if_empty(&self.snell_mode)
                        .filter(|m| !m.eq_ignore_ascii_case("default")),
                });
            }
            Protocol::Masque => {
                let username = none_if_empty(&self.username);
                let password = none_if_empty(&self.password);
                if username.is_some() != password.is_some() {
                    return Err(crate::error::Error::other(
                        "MASQUE 用户名与密码需要同时填写，或同时留空",
                    ));
                }
                let version = match self.masque_version.trim() {
                    "" => None,
                    "1" => Some(1),
                    "2" => Some(2),
                    "3" => Some(3),
                    _ => {
                        return Err(crate::error::Error::other(
                            "MASQUE HTTP 版本只支持留空（默认）、1、2 或 3",
                        ));
                    }
                };
                let mtu: u16 = if self.masque_mtu.trim().is_empty() {
                    1360
                } else {
                    self.masque_mtu
                        .trim()
                        .parse()
                        .map_err(|_| crate::error::Error::other("MASQUE MTU 必须是整数"))?
                };
                if mtu < 1280 {
                    return Err(crate::error::Error::other(
                        "MASQUE MTU 必须在 1280–65535 之间",
                    ));
                }
                credentials.username = username;
                credentials.password = password;
                credentials.masque = Some(MasqueOptions {
                    path: none_if_empty(&self.masque_path),
                    version,
                    disable_version_fallback: self.masque_disable_version_fallback,
                    mtu,
                    headers: parse_header_lines(&self.masque_headers),
                });
            }
            Protocol::Socks | Protocol::Http => {
                let username = self.username.trim();
                let password = self.password.trim();
                if username.is_empty() != password.is_empty() {
                    return Err(crate::error::Error::other(
                        "用户名与密码需要同时填写，或同时留空",
                    ));
                }
                if !username.is_empty() {
                    credentials.username = Some(username.to_string());
                    credentials.password = Some(password.to_string());
                }
            }
            Protocol::Openvpn | Protocol::Openconnect => {
                credentials.username = none_if_empty(self.username.trim());
                credentials.password = none_if_empty(&self.password);
                if protocol == Protocol::Openvpn {
                    self.openvpn.validate()?;
                    if self.insecure {
                        return Err(crate::Error::config(
                            "OpenVPN 不支持跳过证书验证，请填写 CA 或服务器证书指纹",
                        ));
                    }
                    credentials.openvpn = Some(self.openvpn.clone());
                } else {
                    self.openconnect.validate()?;
                    credentials.openconnect = Some(self.openconnect.clone());
                }
            }
            Protocol::Wireguard => {
                let reserved = split_list(&self.wireguard_reserved)
                    .iter()
                    .map(|v| v.parse::<u8>())
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|_| {
                        crate::Error::config("WireGuard reserved 必须是三个 0–255 的整数")
                    })?;
                let wg = WireguardOptions {
                    private_key: self.wireguard_private_key.trim().into(),
                    public_key: self.wireguard_public_key.trim().into(),
                    pre_shared_key: self.wireguard_pre_shared_key.trim().into(),
                    addresses: split_list(&self.wireguard_addresses),
                    allowed_ips: split_list(&self.wireguard_allowed_ips),
                    mtu: self
                        .wireguard_mtu
                        .trim()
                        .parse()
                        .map_err(|_| crate::Error::config("WireGuard MTU 必须是整数"))?,
                    reserved: reserved
                        .try_into()
                        .map_err(|_| crate::Error::config("WireGuard reserved 必须包含三个整数"))?,
                };
                wg.validate()?;
                credentials.wireguard = Some(wg);
            }
            Protocol::Chain => unreachable!("checked at top of into_node"),
        }
        node.credentials = credentials;

        // --- TLS / Reality ----------------------------------------------
        let reality_key = self.reality_public_key.trim();
        let reality_short = self.reality_short_id.trim();
        let reality_spider_x = none_if_empty(self.reality_spider_x.trim());
        let reality_mldsa65_verify = none_if_empty(self.reality_mldsa65_verify.trim());
        let mut tls = TlsOptions::default();
        if !matches!(
            protocol,
            Protocol::Shadowsocks
                | Protocol::Socks
                | Protocol::Wireguard
                | Protocol::Ssh
                | Protocol::Snell
        ) {
            // Protocols that mandate TLS; Reality also implies TLS.
            tls.enabled = self.tls_enabled
                || matches!(
                    protocol,
                    Protocol::Hysteria2
                        | Protocol::Hysteria
                        | Protocol::Tuic
                        | Protocol::Anytls
                        | Protocol::Openvpn
                        | Protocol::Openconnect
                        | Protocol::Shadowtls
                        | Protocol::Naive
                        | Protocol::Masque
                )
                || !reality_key.is_empty();
            tls.server_name = none_if_empty(self.sni.trim());
            tls.insecure = self.insecure;
            tls.alpn = split_list(&self.alpn);
            tls.fingerprint = none_if_empty(self.fingerprint.trim());
            tls.ech_config = none_if_empty(self.tls_ech_config.trim());
            tls.ca_pem = none_if_empty(self.tls_ca_pem.trim());
            tls.cert_sha256 = split_list(&self.tls_cert_sha256);
            if !reality_key.is_empty()
                || !reality_short.is_empty()
                || reality_spider_x.is_some()
                || reality_mldsa65_verify.is_some()
            {
                if reality_key.is_empty() {
                    return Err(crate::error::Error::other(
                        "Reality 需要填写公钥（public key），可从分享链接的 pbk 参数获取",
                    ));
                }
                tls.reality = Some(RealityOptions {
                    public_key: reality_key.to_string(),
                    short_id: reality_short.to_string(),
                    spider_x: reality_spider_x,
                    mldsa65_verify: reality_mldsa65_verify,
                });
                tls.enabled = true;
            }
        }
        node.tls = tls;

        // --- transport ---------------------------------------------------
        let path = normalize_path(&self.transport_path);
        let host = none_if_empty(self.transport_host.trim());
        let service_name = self.transport_service_name.trim().to_string();
        let transport = match self.transport {
            TransportKind::Tcp => Transport::Tcp,
            TransportKind::WebSocket => Transport::WebSocket {
                path,
                host,
                headers: BTreeMap::new(),
                max_early_data: parse_optional_positive_u32(
                    &self.ws_max_early_data,
                    "WebSocket Early Data 字节数",
                )?,
                early_data_header_name: none_if_empty(&self.ws_early_data_header),
            },
            TransportKind::Grpc => {
                if service_name.is_empty() {
                    return Err(crate::error::Error::other(
                        "gRPC 传输需要填写 serviceName（可与服务端任意匹配，常见为 grpc）",
                    ));
                }
                Transport::Grpc { service_name }
            }
            TransportKind::Http2 => Transport::Http2 { path, host },
            TransportKind::HttpUpgrade => Transport::HttpUpgrade { path, host },
            TransportKind::Xhttp => Transport::Xhttp {
                path,
                host,
                mode: self.xhttp_mode,
                headers: BTreeMap::new(),
                extra: None,
            },
            TransportKind::Quic => Transport::Quic,
            TransportKind::Kcp => Transport::Kcp {
                seed: none_if_empty(self.kcp_seed.trim()),
                header_type: none_if_empty(self.kcp_header_type.trim()),
                header_domain: none_if_empty(self.kcp_header_domain.trim()),
                mtu: parse_optional_positive_u32(&self.kcp_mtu, "mKCP MTU")?,
                tti: parse_optional_positive_u32(&self.kcp_tti, "mKCP TTI")?,
                uplink_capacity: parse_optional_u32(&self.kcp_uplink_capacity, "mKCP 上行带宽")?,
                downlink_capacity: parse_optional_u32(
                    &self.kcp_downlink_capacity,
                    "mKCP 下行带宽",
                )?,
                congestion: self.kcp_congestion.then_some(true),
            },
        };
        if matches!(
            protocol,
            Protocol::Hysteria2
                | Protocol::Hysteria
                | Protocol::Tuic
                | Protocol::Anytls
                | Protocol::Wireguard
                | Protocol::Openvpn
                | Protocol::Openconnect
                | Protocol::Shadowtls
                | Protocol::Naive
                | Protocol::Ssh
                | Protocol::Snell
                | Protocol::Masque
                | Protocol::Socks
                | Protocol::Http
        ) && !matches!(transport, Transport::Tcp)
        {
            return Err(crate::error::Error::other(format!(
                "{} 使用自有传输层，不能叠加 WebSocket / gRPC 等传输",
                protocol.display_name()
            )));
        }
        node.transport = transport;

        // --- multiplex & fragment ----------------------------------------
        node.multiplex = MultiplexOptions {
            enabled: self.mux_enabled,
            protocol: self.mux_protocol,
            max_connections: parse_optional_u32(&self.mux_max_connections, "Mux 最大连接数")?,
            min_streams: parse_optional_positive_u32(&self.mux_min_streams, "Mux 最小流数")?,
            max_streams: parse_optional_positive_u32(&self.mux_max_streams, "Mux 最大流数")?,
            padding: self.mux_padding,
            brutal_up_mbps: parse_optional_positive_u32(
                &self.mux_brutal_up_mbps,
                "Mux Brutal 上行带宽",
            )?,
            brutal_down_mbps: parse_optional_positive_u32(
                &self.mux_brutal_down_mbps,
                "Mux Brutal 下行带宽",
            )?,
            xudp_concurrency: parse_optional_positive_u32(
                &self.mux_xudp_concurrency,
                "XUDP 并发数",
            )?,
        };
        if node.multiplex.enabled
            && node.multiplex.max_connections == Some(0)
            && node.multiplex.xudp_concurrency.is_none()
        {
            return Err(crate::Error::config(
                "Mux 最大连接数为 0 时，请设置 XUDP 并发数或将最大连接数留空",
            ));
        }
        node.fragment = FragmentOptions {
            enabled: self.fragment_enabled,
            packets: none_if_empty(&self.fragment_packets),
            length: none_if_empty(&self.fragment_length),
            interval_ms: none_if_empty(&self.fragment_interval_ms),
            record_fragment: self.fragment_record,
            udp_noise: self.fragment_udp_noise,
        };

        if protocol.is_vpn() {
            if node.tls.reality.is_some()
                || node.tls.fingerprint.is_some()
                || !node.tls.alpn.is_empty()
            {
                return Err(crate::Error::config(
                    "OpenVPN / OpenConnect 不支持通用 Reality、uTLS 或 ALPN 选项，请使用 VPN 参数",
                ));
            }
            let certificate = node
                .credentials
                .openvpn
                .as_ref()
                .map(|o| &o.certificates)
                .or_else(|| {
                    node.credentials
                        .openconnect
                        .as_ref()
                        .map(|o| &o.certificates)
                })
                .unwrap();
            let password_auth = node
                .credentials
                .username
                .as_ref()
                .is_some_and(|s| !s.is_empty())
                && node
                    .credentials
                    .password
                    .as_ref()
                    .is_some_and(|s| !s.is_empty());
            let session_auth = node
                .credentials
                .openconnect
                .as_ref()
                .is_some_and(|o| !o.cookie.is_empty());
            if !password_auth && certificate.certificate_pem.is_empty() && !session_auth {
                return Err(crate::Error::config(
                    "请填写 VPN 账号密码、客户端证书或已认证会话",
                ));
            }
        }

        Ok(node)
    }

    fn require_uuid(&self) -> crate::error::Result<String> {
        let raw = self.uuid.trim();
        if raw.is_empty() {
            return Err(crate::error::Error::other(
                "该协议需要 UUID / 用户 ID，请填写服务端提供的 id",
            ));
        }
        if uuid::Uuid::parse_str(raw).is_err() {
            return Err(crate::error::Error::other(
                "UUID 格式无效，应为 8-4-4-4-12 的十六进制（例如 11111111-2222-3333-4444-555555555555）",
            ));
        }
        Ok(raw.to_string())
    }

    fn require_password(&self) -> crate::error::Result<String> {
        let password = self.password.trim();
        if password.is_empty() {
            return Err(crate::error::Error::other("该协议需要填写密码"));
        }
        Ok(password.to_string())
    }
}

pub(crate) fn parse_header_lines(raw: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let k = k.trim();
            let v = v.trim();
            if !k.is_empty() && !v.is_empty() {
                map.insert(k.to_string(), v.to_string());
            }
        }
    }
    map
}

pub(crate) fn format_header_lines(headers: &BTreeMap<String, String>) -> String {
    headers
        .iter()
        .map(|(k, v)| format!("{k}: {v}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn split_lines_or_commas(value: &str) -> Vec<String> {
    value
        .split(['\n', '\r', ',', ';'])
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

fn parse_optional_u32(raw: &str, label: &str) -> crate::error::Result<Option<u32>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<u32>()
        .map(Some)
        .map_err(|_| crate::error::Error::other(format!("{label} 必须是整数")))
}

fn parse_optional_positive_u32(raw: &str, label: &str) -> crate::error::Result<Option<u32>> {
    let value = parse_optional_u32(raw, label)?;
    if matches!(value, Some(0)) {
        return Err(crate::error::Error::other(format!("{label} 必须大于 0")));
    }
    Ok(value)
}

fn none_if_empty(value: &str) -> Option<String> {
    if value.trim().is_empty() {
        None
    } else {
        Some(value.trim().to_string())
    }
}

fn split_list(value: &str) -> Vec<String> {
    value
        .split([',', ' ', ';'])
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

fn normalize_path(value: &str) -> String {
    let path = value.trim();
    if path.is_empty() {
        "/".into()
    } else if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GroupKind {
    #[default]
    Selector,
    UrlTest,
    Fallback,
    LoadBalance,
}

impl GroupKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            GroupKind::Selector => "selector",
            GroupKind::UrlTest => "urltest",
            GroupKind::Fallback => "fallback",
            GroupKind::LoadBalance => "loadbalance",
        }
    }
    pub fn display_name(&self) -> &'static str {
        match self {
            GroupKind::Selector => "手动选择",
            GroupKind::UrlTest => "自动测速",
            GroupKind::Fallback => "故障转移",
            GroupKind::LoadBalance => "负载均衡",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "select" | "selector" => Some(GroupKind::Selector),
            "url-test" | "urltest" => Some(GroupKind::UrlTest),
            "fallback" => Some(GroupKind::Fallback),
            "load-balance" | "loadbalance" => Some(GroupKind::LoadBalance),
            _ => None,
        }
    }
}

fn default_interval() -> u64 {
    300
}
fn default_tolerance() -> u32 {
    50
}
fn default_true() -> bool {
    true
}

/// GroupDefault keeps native selection except for ordered failover groups.
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SwitchMode {
    #[default]
    GroupDefault,
    Off,
    Failover,
    Health,
    Latency,
    Throughput,
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum HealthProfile {
    #[default]
    General,
    Ai,
    Streaming,
    LowLatency,
    Bulk,
    MeshExit,
}

impl HealthProfile {
    pub const fn group_choices() -> [Self; 5] {
        [
            Self::General,
            Self::Ai,
            Self::Streaming,
            Self::LowLatency,
            Self::Bulk,
        ]
    }

    pub const fn default_sticky_session(self) -> bool {
        matches!(self, Self::Ai)
    }
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FallbackScope {
    #[default]
    Group,
    SameSubscription,
    SameRegion,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct NodeSwitchPolicy {
    pub mode: SwitchMode,
    pub fallback: FallbackScope,
    pub consecutive_failures: u8,
    pub health_profile: HealthProfile,
    pub sticky_session: bool,
}

impl Default for NodeSwitchPolicy {
    fn default() -> Self {
        Self {
            mode: SwitchMode::GroupDefault,
            fallback: FallbackScope::Group,
            consecutive_failures: 2,
            health_profile: HealthProfile::General,
            sticky_session: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OutboundGroup {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub kind: GroupKind,
    #[serde(default)]
    pub switch_policy: NodeSwitchPolicy,
    #[serde(default)]
    pub members: Vec<String>,
    #[serde(default)]
    pub selected: Option<String>,
    #[serde(default = "default_interval")]
    pub interval_secs: u64,
    #[serde(default = "default_tolerance")]
    pub tolerance_ms: u32,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl OutboundGroup {
    pub fn new(name: impl Into<String>, kind: GroupKind) -> Self {
        Self {
            id: new_id("group"),
            name: name.into(),
            kind,
            switch_policy: Default::default(),
            members: Vec::new(),
            selected: None,
            interval_secs: default_interval(),
            tolerance_ms: default_tolerance(),
            url: None,
            enabled: true,
        }
    }
    pub fn tag(&self) -> String {
        format!("group-{}", self.id)
    }
    pub fn switch_mode(&self) -> SwitchMode {
        match (self.switch_policy.mode, self.kind) {
            (SwitchMode::GroupDefault, GroupKind::Selector) => SwitchMode::Off,
            (SwitchMode::GroupDefault, GroupKind::Fallback) => SwitchMode::Failover,
            (mode, _) => mode,
        }
    }

    pub fn managed(&self) -> bool {
        matches!(
            self.switch_mode(),
            SwitchMode::Failover
                | SwitchMode::Health
                | SwitchMode::Latency
                | SwitchMode::Throughput
        )
    }

    pub fn manually_selectable(&self) -> bool {
        self.switch_mode() == SwitchMode::Off
    }

    pub fn active_node(&self) -> Option<&String> {
        self.selected.as_ref().or_else(|| self.members.first())
    }
    /// Repairs a stale selection. Returns true when it changed.
    pub fn repair(&mut self) -> bool {
        let before = self.selected.clone();
        if self.members.is_empty() {
            self.selected = None;
        } else if self
            .selected
            .as_ref()
            .map(|s| !self.members.contains(s))
            .unwrap_or(true)
        {
            self.selected = self.members.first().cloned();
        }
        before != self.selected
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn wireguard_rejects_invalid_keys_addresses_and_reserved_bytes() {
        let mut draft = NodeDraft {
            protocol: Protocol::Wireguard,
            server: "example.com".into(),
            port: 51820,
            wireguard_private_key: crate::util::encode_base64(&[1; 32]),
            wireguard_public_key: crate::util::encode_base64(&[2; 32]),
            wireguard_addresses: "10.0.0.2/32".into(),
            ..Default::default()
        };
        assert!(draft.into_node(CoreKind::SingBox).is_ok());
        draft.wireguard_reserved = "1,2,256".into();
        assert!(draft.into_node(CoreKind::SingBox).is_err());
        draft.wireguard_reserved = "1,2,3".into();
        draft.wireguard_addresses = "invalid".into();
        assert!(draft.into_node(CoreKind::SingBox).is_err());
        draft.wireguard_addresses = "10.0.0.2/32".into();
        draft.wireguard_private_key = "secret-invalid-key".into();
        let error = draft.into_node(CoreKind::SingBox).unwrap_err().to_string();
        assert!(!error.contains("secret-invalid-key"));
    }

    #[test]
    fn editing_roundtrips_imported_parameters_and_all_transports() {
        let transports = [
            Transport::Tcp,
            Transport::WebSocket {
                path: "/custom".into(),
                host: Some("cdn.example.com".into()),
                headers: BTreeMap::from([("X-Test".into(), "fixture".into())]),
                max_early_data: Some(2048),
                early_data_header_name: Some("Sec-WebSocket-Protocol".into()),
            },
            Transport::Grpc {
                service_name: "proxy".into(),
            },
            Transport::Http2 {
                path: "/h2".into(),
                host: Some("h2.example.com".into()),
            },
            Transport::HttpUpgrade {
                path: "/upgrade".into(),
                host: None,
            },
            Transport::Xhttp {
                path: "/xhttp".into(),
                host: Some("xhttp.example.com".into()),
                mode: XhttpMode::PacketUp,
                headers: BTreeMap::from([("X-Xhttp".into(), "1".into())]),
                extra: Some(serde_json::json!({ "noGRPCHeader": true })),
            },
            Transport::Quic,
            Transport::Kcp {
                seed: Some("fixture-seed".into()),
                header_type: Some("dtls".into()),
                header_domain: Some("kcp.example.com".into()),
                mtu: Some(1350),
                tti: Some(50),
                uplink_capacity: Some(10),
                downlink_capacity: Some(50),
                congestion: Some(true),
            },
        ];
        for transport in transports {
            let mut node = vless_draft().into_node(CoreKind::SingBox).unwrap();
            node.transport = transport;
            node.credentials.alter_id = 64;
            node.credentials.plugin = Some("fixture-plugin".into());
            node.tls.server_name = Some("tls.example.com".into());
            node.tls.alpn = vec!["h2".into(), "http/1.1".into()];
            node.tls.fingerprint = Some("chrome".into());
            node.tls.ech_config = Some("fixture-ech-base64".into());
            node.tls.ca_pem =
                Some("-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----".into());
            node.tls.cert_sha256 = vec!["deadbeef".into()];
            node.tls.reality = Some(RealityOptions {
                public_key: "fixture-key".into(),
                short_id: "abcd".into(),
                spider_x: Some("/spider".into()),
                mldsa65_verify: Some("pqv-fixture".into()),
            });
            node.multiplex = MultiplexOptions {
                enabled: true,
                protocol: MultiplexProtocol::Yamux,
                max_connections: Some(4),
                min_streams: Some(2),
                max_streams: Some(16),
                padding: true,
                brutal_up_mbps: Some(50),
                brutal_down_mbps: Some(200),
                xudp_concurrency: Some(8),
            };
            node.fragment = FragmentOptions {
                enabled: true,
                packets: Some("tlshello".into()),
                length: Some("10-50".into()),
                interval_ms: Some("10-20".into()),
                record_fragment: true,
                udp_noise: true,
            };
            node.tags = vec!["tag with spaces".into(), "other".into()];
            node.source = NodeSource::Subscription;
            node.subscription_id = Some("fixture-subscription".into());
            node.enabled = false;
            node.udp = false;
            node.sort = 42;
            assert_eq!(
                NodeDraft::from(&node)
                    .apply_to(&node, CoreKind::SingBox)
                    .unwrap(),
                node
            );
        }
    }

    #[test]
    fn editing_https_proxy_preserves_tls_and_protocol_changes_clear_old_credentials() {
        let mut node = Node::new("https", Protocol::Http, "proxy.example.com", 443);
        node.tls.enabled = true;
        node.tls.server_name = Some("tls.example.com".into());
        assert_eq!(
            NodeDraft::from(&node)
                .apply_to(&node, CoreKind::SingBox)
                .unwrap(),
            node
        );
        let mut draft = NodeDraft::from(&node);
        draft.protocol = Protocol::Trojan;
        draft.password = "fixture-password".into();
        node.credentials.plugin = Some("old-plugin".into());
        let edited = draft.apply_to(&node, CoreKind::SingBox).unwrap();
        assert_eq!(edited.id, node.id);
        assert_eq!(
            edited.credentials.password.as_deref(),
            Some("fixture-password")
        );
        assert!(edited.credentials.plugin.is_none());
    }

    #[test]
    fn anytls_manual_requires_password_and_tls() {
        let mut draft = NodeDraft {
            protocol: Protocol::Anytls,
            server: "example.com".into(),
            port: 443,
            ..Default::default()
        };
        assert!(draft.into_node(CoreKind::SingBox).is_err());
        draft.password = "fixture-password".into();
        let node = draft.into_node(CoreKind::SingBox).unwrap();
        assert!(node.tls.enabled);
        assert_eq!(
            node.credentials.password.as_deref(),
            Some("fixture-password")
        );
        assert!(
            draft
                .into_node(CoreKind::Xray)
                .unwrap_err()
                .to_string()
                .contains("sing-box")
        );
        draft.transport = TransportKind::WebSocket;
        assert!(draft.into_node(CoreKind::SingBox).is_err());
    }

    use super::*;
    use crate::model::CoreKind;

    fn vless_draft() -> NodeDraft {
        NodeDraft {
            name: "东京 VLESS".into(),
            protocol: Protocol::Vless,
            server: "jp.example.com".into(),
            port: 443,
            uuid: "11111111-2222-3333-4444-555555555555".into(),
            tls_enabled: true,
            sni: "jp.example.com".into(),
            transport: TransportKind::WebSocket,
            transport_path: "ws".into(),
            transport_host: "cdn.example.com".into(),
            alpn: "h2, http/1.1".into(),
            tags: "日本, 手动".into(),
            ..Default::default()
        }
    }

    #[test]
    fn xudp_only_draft_can_be_saved_after_disabling_multiplexing() {
        let mut draft = vless_draft();
        draft.mux_enabled = true;
        draft.mux_max_connections = "0".into();
        draft.mux_xudp_concurrency = "9".into();
        let node = draft.into_node(CoreKind::Xray).unwrap();
        let mut edited = NodeDraft::from(&node);
        edited.mux_xudp_concurrency.clear();
        assert!(edited.into_node(CoreKind::Xray).is_err());
        edited.mux_enabled = false;
        assert!(!edited.into_node(CoreKind::Xray).unwrap().multiplex.enabled);
    }

    #[test]
    fn manual_vless_draft_builds_node() {
        let node = vless_draft().into_node(CoreKind::SingBox).unwrap();
        assert_eq!(node.protocol, Protocol::Vless);
        assert_eq!(node.server, "jp.example.com");
        assert_eq!(node.port, 443);
        assert_eq!(node.source, NodeSource::Manual);
        assert_eq!(
            node.credentials.uuid.as_deref(),
            Some("11111111-2222-3333-4444-555555555555")
        );
        assert!(node.tls.enabled);
        assert_eq!(node.tls.alpn, vec!["h2", "http/1.1"]);
        assert_eq!(node.tags, vec!["日本", "手动"]);
        match node.transport {
            Transport::WebSocket { path, host, .. } => {
                assert_eq!(path, "/ws", "missing slash is added");
                assert_eq!(host.as_deref(), Some("cdn.example.com"));
            }
            other => panic!("unexpected transport: {other:?}"),
        }
    }

    #[test]
    fn manual_draft_falls_back_to_endpoint_name() {
        let mut draft = vless_draft();
        draft.name = "   ".into();
        let node = draft.into_node(CoreKind::SingBox).unwrap();
        assert_eq!(node.name, "jp.example.com:443");
    }

    #[test]
    fn manual_draft_rejects_bad_endpoint_and_uuid() {
        let mut draft = vless_draft();
        draft.server = "https://jp.example.com".into();
        assert!(
            draft
                .into_node(CoreKind::SingBox)
                .unwrap_err()
                .to_string()
                .contains("不要带协议头")
        );

        let mut draft = vless_draft();
        draft.uuid = "not-a-uuid".into();
        assert!(
            draft
                .into_node(CoreKind::SingBox)
                .unwrap_err()
                .to_string()
                .contains("UUID 格式无效")
        );

        let mut draft = vless_draft();
        draft.uuid = String::new();
        assert!(
            draft
                .into_node(CoreKind::SingBox)
                .unwrap_err()
                .to_string()
                .contains("需要 UUID")
        );

        let mut draft = vless_draft();
        draft.port = 0;
        assert!(
            draft
                .into_node(CoreKind::SingBox)
                .unwrap_err()
                .to_string()
                .contains("端口")
        );
    }

    #[test]
    fn manual_draft_respects_core_capabilities() {
        let draft = NodeDraft {
            protocol: Protocol::Hysteria2,
            server: "de.example.com".into(),
            port: 8443,
            password: "secret".into(),
            ..Default::default()
        };
        let sb_node = draft.into_node(CoreKind::SingBox).unwrap();
        assert!(sb_node.tls.enabled, "Hysteria2 is always TLS");
        assert!(sb_node.usable_with(CoreKind::SingBox));
        assert!(
            draft
                .into_node(CoreKind::Xray)
                .unwrap()
                .usable_with(CoreKind::Xray)
        );

        let tuic = NodeDraft {
            protocol: Protocol::Tuic,
            server: "tuic.example.com".into(),
            port: 8443,
            uuid: "11111111-2222-3333-4444-555555555555".into(),
            password: "secret".into(),
            ..Default::default()
        };
        assert!(tuic.into_node(CoreKind::SingBox).is_ok());
        let err = tuic.into_node(CoreKind::Xray).unwrap_err().to_string();
        assert!(err.contains("sing-box"), "actionable hint: {err}");

        let mut xhttp = vless_draft();
        xhttp.transport = TransportKind::Xhttp;
        xhttp.xhttp_mode = XhttpMode::PacketUp;
        let xhttp_node = xhttp.into_node(CoreKind::Xray).unwrap();
        assert!(xhttp_node.usable_with(CoreKind::Xray));
        assert!(!xhttp_node.usable_with(CoreKind::SingBox));
        let err = xhttp.into_node(CoreKind::SingBox).unwrap_err().to_string();
        assert!(err.contains("Xray"), "actionable hint: {err}");

        let mut kcp = vless_draft();
        kcp.transport = TransportKind::Kcp;
        kcp.tls_enabled = false;
        kcp.kcp_header_type = "dtls".into();
        let kcp_node = kcp.into_node(CoreKind::Xray).unwrap();
        assert!(!kcp_node.usable_with(CoreKind::SingBox));
        assert!(kcp.into_node(CoreKind::SingBox).is_err());

        let mut encrypted = vless_draft();
        encrypted.transport = TransportKind::Tcp;
        encrypted.tls_enabled = false;
        encrypted.vless_encryption = "mlkem768x25519plus.native.0rtt.example".into();
        let enc_node = encrypted.into_node(CoreKind::Xray).unwrap();
        assert!(enc_node.usable_with(CoreKind::Xray));
        assert!(!enc_node.usable_with(CoreKind::SingBox));
        assert!(encrypted.into_node(CoreKind::SingBox).is_err());
    }

    #[test]
    fn manual_draft_validates_reality_and_transport_combinations() {
        let mut draft = vless_draft();
        draft.reality_short_id = "abcd1234".into();
        assert!(
            draft
                .into_node(CoreKind::SingBox)
                .unwrap_err()
                .to_string()
                .contains("public key")
        );

        let mut draft = vless_draft();
        draft.tls_enabled = false;
        draft.reality_public_key = "ml58sJg9puxNs502V-apSbKQGLslmU4T3W6btDPizWI".into();
        let node = draft.into_node(CoreKind::SingBox).unwrap();
        assert!(node.tls.enabled, "Reality implies TLS");
        assert!(node.tls.reality.is_some());

        let mut draft = vless_draft();
        draft.protocol = Protocol::Hysteria2;
        draft.password = "secret".into();
        draft.transport = TransportKind::WebSocket;
        assert!(
            draft
                .into_node(CoreKind::SingBox)
                .unwrap_err()
                .to_string()
                .contains("自有传输层")
        );
    }

    #[test]
    fn manual_draft_shadowsocks_and_plain_proxy_rules() {
        let mut draft = NodeDraft {
            protocol: Protocol::Shadowsocks,
            server: "ss.example.com".into(),
            port: 8388,
            password: "secret".into(),
            tls_enabled: true,
            ..Default::default()
        };
        assert!(
            draft
                .into_node(CoreKind::SingBox)
                .unwrap_err()
                .to_string()
                .contains("加密方式")
        );
        draft.method = "aes-256-gcm".into();
        let node = draft.into_node(CoreKind::SingBox).unwrap();
        assert!(!node.tls.enabled, "plain proxies drop TLS fields");
        assert_eq!(node.credentials.method.as_deref(), Some("aes-256-gcm"));

        let mut draft = NodeDraft {
            protocol: Protocol::Socks,
            server: "socks.example.com".into(),
            port: 1080,
            username: "user".into(),
            ..Default::default()
        };
        assert!(
            draft
                .into_node(CoreKind::SingBox)
                .unwrap_err()
                .to_string()
                .contains("同时填写")
        );
        draft.password = "pass".into();
        let node = draft.into_node(CoreKind::SingBox).unwrap();
        assert_eq!(node.credentials.username.as_deref(), Some("user"));
    }

    #[test]
    fn transport_label_reflects_protocol_native_transport() {
        let tuic = Node::new("HK-TUIC", Protocol::Tuic, "203.0.113.10", 443);
        assert_eq!(tuic.transport_label(), "quic");

        let hy2 = Node::new("HK-Hy2", Protocol::Hysteria2, "203.0.113.11", 443);
        assert_eq!(hy2.transport_label(), "quic");

        let hy1 = Node::new("HK-Hy1", Protocol::Hysteria, "203.0.113.17", 443);
        assert_eq!(hy1.transport_label(), "quic");

        let wg = Node::new("WG", Protocol::Wireguard, "203.0.113.12", 51820);
        assert_eq!(wg.transport_label(), "udp");

        let mut ovpn = Node::new("OVPN", Protocol::Openvpn, "203.0.113.13", 1194);
        assert_eq!(ovpn.transport_label(), "udp");
        ovpn.credentials.openvpn = Some(OpenVpnOptions {
            transport: "tcp-client".into(),
            ..Default::default()
        });
        assert_eq!(ovpn.transport_label(), "tcp");

        let oc = Node::new("OC", Protocol::Openconnect, "203.0.113.14", 443);
        assert_eq!(oc.transport_label(), "tls");

        let mut vmess = Node::new("VMess", Protocol::Vmess, "203.0.113.15", 443);
        vmess.transport = Transport::WebSocket {
            path: "/ws".into(),
            host: None,
            headers: BTreeMap::new(),
            max_early_data: None,
            early_data_header_name: None,
        };
        assert_eq!(vmess.transport_label(), "ws");

        let anytls = Node::new("AnyTLS", Protocol::Anytls, "203.0.113.16", 443);
        assert_eq!(anytls.transport_label(), "tcp");

        let masque = Node::new("Masque", Protocol::Masque, "203.0.113.18", 443);
        assert_eq!(masque.transport_label(), "quic");
    }

    #[test]
    fn phase2_six_protocols_validate_and_roundtrip_via_draft() {
        assert_eq!(Protocol::all().len(), 18);
        assert!(Protocol::Masque.is_singbox_endpoint());
        assert!(!Protocol::Naive.is_singbox_endpoint());
        for p in [
            Protocol::Shadowtls,
            Protocol::Naive,
            Protocol::Ssh,
            Protocol::Snell,
            Protocol::Hysteria,
            Protocol::Masque,
        ] {
            assert!(p.supported_by(CoreKind::SingBox));
            assert!(!p.supported_by(CoreKind::Xray));
            assert_eq!(Protocol::parse(p.as_str()), Some(p));
        }

        let shadowtls = NodeDraft {
            protocol: Protocol::Shadowtls,
            server: "st.example.com".into(),
            port: 443,
            password: "outer-secret".into(),
            sni: "cdn.example.com".into(),
            shadowtls_inner_protocol: "shadowsocks".into(),
            shadowtls_inner_method: "aes-256-gcm".into(),
            shadowtls_inner_password: "inner-secret".into(),
            udp_over_tcp: true,
            ..Default::default()
        };
        let node = shadowtls.into_node(CoreKind::SingBox).unwrap();
        assert!(node.tls.enabled);
        assert!(node.udp_over_tcp);
        assert_eq!(
            NodeDraft::from(&node)
                .apply_to(&node, CoreKind::SingBox)
                .unwrap(),
            node
        );

        let naive = NodeDraft {
            protocol: Protocol::Naive,
            server: "naive.example.com".into(),
            port: 443,
            username: "alice".into(),
            password: "fixture-password".into(),
            naive_quic: true,
            naive_congestion_control: "bbr".into(),
            naive_insecure_concurrency: "4".into(),
            naive_extra_headers: "X-Custom: ok".into(),
            udp_over_tcp: true,
            ..Default::default()
        };
        let node = naive.into_node(CoreKind::SingBox).unwrap();
        assert_eq!(node.transport_label(), "quic");
        assert_eq!(
            NodeDraft::from(&node)
                .apply_to(&node, CoreKind::SingBox)
                .unwrap(),
            node
        );

        let ssh = NodeDraft {
            protocol: Protocol::Ssh,
            server: "ssh.example.com".into(),
            port: 22,
            username: "deploy".into(),
            ssh_private_key:
                "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----"
                    .into(),
            ssh_private_key_passphrase: "pass".into(),
            ssh_host_key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA".into(),
            ssh_host_key_algorithms: "ssh-ed25519".into(),
            ssh_client_version: "SSH-2.0-OpenSSH_9.0".into(),
            ..Default::default()
        };
        let node = ssh.into_node(CoreKind::SingBox).unwrap();
        assert!(!node.tls.enabled);
        assert_eq!(
            NodeDraft::from(&node)
                .apply_to(&node, CoreKind::SingBox)
                .unwrap(),
            node
        );

        let snell = NodeDraft {
            protocol: Protocol::Snell,
            server: "snell.example.com".into(),
            port: 8443,
            password: "psk-fixture".into(),
            snell_version: 6,
            snell_mode: "unshaped".into(),
            ..Default::default()
        };
        let node = snell.into_node(CoreKind::SingBox).unwrap();
        assert!(!node.tls.enabled);
        assert_eq!(
            NodeDraft::from(&node)
                .apply_to(&node, CoreKind::SingBox)
                .unwrap(),
            node
        );

        let hy1 = NodeDraft {
            protocol: Protocol::Hysteria,
            server: "hy1.example.com".into(),
            port: 443,
            password: "hy1-auth".into(),
            obfs: "xplus-key".into(),
            server_ports: "20000-20010".into(),
            hop_interval_secs: "30".into(),
            ..Default::default()
        };
        let node = hy1.into_node(CoreKind::SingBox).unwrap();
        assert_eq!(node.credentials.up_mbps, Some(100));
        assert_eq!(node.credentials.down_mbps, Some(100));
        assert_eq!(
            NodeDraft::from(&node)
                .apply_to(&node, CoreKind::SingBox)
                .unwrap(),
            node
        );

        let masque = NodeDraft {
            protocol: Protocol::Masque,
            server: "masque.example.com".into(),
            port: 443,
            username: "u".into(),
            password: "p".into(),
            masque_path: "/.well-known/masque/udp/{target_host}/{target_port}/".into(),
            masque_version: "3".into(),
            masque_disable_version_fallback: true,
            masque_mtu: "1360".into(),
            masque_headers: "User-Agent: xrose".into(),
            ..Default::default()
        };
        let node = masque.into_node(CoreKind::SingBox).unwrap();
        assert!(node.tls.enabled);
        assert_eq!(
            NodeDraft::from(&node)
                .apply_to(&node, CoreKind::SingBox)
                .unwrap(),
            node
        );
    }

    #[test]
    fn udp_relay_capability_and_draft_normalization() {
        assert!(!Protocol::Ssh.supports_udp_relay());
        assert!(!Protocol::Http.supports_udp_relay());
        assert!(Protocol::Socks.supports_udp_relay());
        assert!(Protocol::Hysteria2.supports_udp_relay());

        let mut ssh = Node::new("SSH", Protocol::Ssh, "203.0.113.10", 22);
        assert!(!ssh.udp);
        assert_eq!(
            ssh.udp_relay_capability(),
            UdpRelayCapability::ProtocolUnsupported
        );
        // Legacy persisted config with udp=true still reports ProtocolUnsupported and normalizes on draft load.
        ssh.udp = true;
        assert_eq!(
            ssh.udp_relay_capability(),
            UdpRelayCapability::ProtocolUnsupported
        );
        assert!(!NodeDraft::from(&ssh).udp);

        let mut socks = Node::new("SOCKS", Protocol::Socks, "127.0.0.1", 1080);
        assert!(socks.udp);
        assert_eq!(socks.udp_relay_capability(), UdpRelayCapability::Enabled);
        assert!(socks.requires_upstream_udp_for_udp_relay());
        socks.udp_over_tcp = true;
        assert!(!socks.requires_upstream_udp_for_udp_relay());
        socks.udp = false;
        assert_eq!(socks.udp_relay_capability(), UdpRelayCapability::Disabled);

        let mut naive = Node::new("Naive", Protocol::Naive, "203.0.113.11", 443);
        assert_eq!(
            naive.udp_relay_capability(),
            UdpRelayCapability::RequiresUdpOverTcp
        );
        naive.udp_over_tcp = true;
        assert_eq!(naive.udp_relay_capability(), UdpRelayCapability::Enabled);
        naive.udp = false;
        assert_eq!(naive.udp_relay_capability(), UdpRelayCapability::Disabled);

        let bare_st = Node::new("ShadowTLS", Protocol::Shadowtls, "203.0.113.12", 443);
        assert_eq!(
            bare_st.udp_relay_capability(),
            UdpRelayCapability::RequiresInnerProtocol
        );

        let ssh_draft = NodeDraft {
            protocol: Protocol::Ssh,
            server: "203.0.113.10".into(),
            port: 22,
            username: "deploy".into(),
            password: "fixture-password".into(),
            udp: true,
            ..Default::default()
        };
        let ssh_node = ssh_draft.into_node(CoreKind::SingBox).unwrap();
        assert!(!ssh_node.udp);

        let socks_ws = NodeDraft {
            protocol: Protocol::Socks,
            server: "127.0.0.1".into(),
            port: 1080,
            transport: TransportKind::WebSocket,
            ..Default::default()
        };
        assert!(
            socks_ws
                .into_node(CoreKind::SingBox)
                .unwrap_err()
                .to_string()
                .contains("自有传输层")
        );

        let http_ws = NodeDraft {
            protocol: Protocol::Http,
            server: "127.0.0.1".into(),
            port: 8080,
            transport: TransportKind::WebSocket,
            ..Default::default()
        };
        assert!(
            http_ws
                .into_node(CoreKind::SingBox)
                .unwrap_err()
                .to_string()
                .contains("自有传输层")
        );
    }
}
