//! Subscription format detection and parsing: share links, base64 blobs,
//! Clash YAML, SIP008 and sing-box JSON.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_yaml::Value;

use crate::model::{GroupKind, Node, Protocol, RealityOptions, TlsOptions, Transport};
use crate::util::{decode_base64_any, looks_base64, truthy};

use super::links::parse_share_link;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SourceFormat {
    ShareLinks,
    Base64,
    ClashYaml,
    Sip008,
    SingBoxJson,
    OpenVpn,
    #[default]
    Unknown,
}

impl SourceFormat {
    pub fn label(&self) -> &'static str {
        match self {
            SourceFormat::ShareLinks => "分享链接",
            SourceFormat::Base64 => "Base64 订阅",
            SourceFormat::ClashYaml => "Clash YAML",
            SourceFormat::Sip008 => "SIP008",
            SourceFormat::SingBoxJson => "sing-box JSON",
            SourceFormat::OpenVpn => "OpenVPN 配置",
            SourceFormat::Unknown => "未知格式",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedGroup {
    pub name: String,
    pub kind: GroupKind,
    /// Member names as written in the subscription (flattened for nested groups).
    pub members: Vec<String>,
    /// Optional default/selected member node name.
    pub default_member: Option<String>,
    /// Optional URLTest probe URL.
    pub url: Option<String>,
    /// Optional URLTest probe interval in seconds.
    pub interval_secs: Option<u64>,
    /// Optional URLTest tolerance in milliseconds.
    pub tolerance_ms: Option<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedSubscription {
    pub format: SourceFormat,
    pub nodes: Vec<Node>,
    pub groups: Vec<ParsedGroup>,
    /// Parsed routing rules, rule sets, final action and domain strategy (when present).
    pub routing: Option<crate::config_import::ParsedRouting>,
    /// Parsed DNS configuration (when present).
    pub dns: Option<crate::model::DnsConfig>,
    /// Name of the default outbound group (e.g. from `route.final` or primary selector).
    pub default_group: Option<String>,
    /// Maps temporary group IDs referenced inside `routing` / `dns` back to group names.
    pub group_names_by_id: BTreeMap<String, String>,
    pub warnings: Vec<String>,
}

impl ParsedSubscription {
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn has_routing(&self) -> bool {
        self.routing.as_ref().is_some_and(|r| !r.is_empty())
    }

    pub fn has_dns(&self) -> bool {
        self.dns.is_some()
    }
}

/// Full parse, including outer base64 decoding and format detection.
pub fn parse_subscription(content: &str) -> ParsedSubscription {
    let content = content.trim_start_matches('\u{feff}').trim();
    if content.is_empty() {
        return ParsedSubscription {
            warnings: vec!["订阅内容为空".into()],
            ..Default::default()
        };
    }

    if super::openvpn::detect(content) {
        return super::openvpn::parse(content);
    }

    if looks_base64(content) && !content.contains("://") {
        if let Some(decoded) = decode_base64_any(content) {
            if let Ok(text) = String::from_utf8(decoded) {
                let mut parsed = parse_subscription(&text);
                if !parsed.is_empty() {
                    if parsed.format == SourceFormat::ShareLinks {
                        parsed.format = SourceFormat::Base64;
                    }
                    return parsed;
                }
            }
        }
    }

    let lower = content.to_ascii_lowercase();
    if content.starts_with('{')
        || content.starts_with('[')
        || content.starts_with("//")
        || content.starts_with("/*")
    {
        let stripped = crate::config_import::strip_json_comments(content);
        let json_candidate = stripped.trim();
        if (json_candidate.starts_with('{') || json_candidate.starts_with('['))
            && let Ok(value) = serde_json::from_str::<serde_json::Value>(json_candidate)
        {
            let mut parsed = if value.get("outbounds").is_some()
                || value.get("endpoints").is_some()
                || value.get("route").is_some()
                || value.get("dns").is_some()
            {
                parse_singbox_json(&value)
            } else if value.get("servers").is_some() {
                parse_sip008(&value)
            } else {
                ParsedSubscription {
                    format: SourceFormat::Unknown,
                    warnings: vec!["无法识别的 JSON 订阅结构".into()],
                    ..Default::default()
                }
            };
            if value.get("proxies").is_some() {
                // Clash's JSON-ish superset: its YAML parser handles JSON too.
                let mut yaml_parsed = parse_clash_yaml(json_candidate);
                if !yaml_parsed.nodes.is_empty() {
                    yaml_parsed.warnings.extend(parsed.warnings);
                    parsed = yaml_parsed;
                }
            }
            return parsed;
        }
    }
    if lower.contains("proxies:") || lower.contains("proxy-groups:") {
        let parsed = parse_clash_yaml(content);
        if !parsed.nodes.is_empty() {
            return parsed;
        }
    }
    parse_share_links(content)
}

pub fn parse_share_links(content: &str) -> ParsedSubscription {
    let mut parsed = ParsedSubscription {
        format: SourceFormat::ShareLinks,
        ..Default::default()
    };
    let mut unparsed = 0usize;
    for line in content.split(['\r', '\n']) {
        let line = line.trim().trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        // Some providers prefix nodes with metadata lines.
        if line.starts_with("STATUS=") || line.starts_with("REMARKS=") {
            continue;
        }
        match parse_share_link(line) {
            Some(node) => parsed.nodes.push(node),
            None => unparsed += 1,
        }
    }
    if parsed.nodes.is_empty() {
        parsed.format = SourceFormat::Unknown;
        parsed.warnings.push("订阅中没有可识别的分享链接".into());
    } else if unparsed > 0 {
        parsed
            .warnings
            .push(format!("{unparsed} 行无法解析，已跳过"));
    }
    parsed
}

pub fn parse_clash_yaml(content: &str) -> ParsedSubscription {
    let mut parsed = ParsedSubscription {
        format: SourceFormat::ClashYaml,
        ..Default::default()
    };
    let root: Value = match serde_yaml::from_str(content) {
        Ok(value) => value,
        Err(err) => {
            parsed.warnings.push(format!("YAML 解析失败：{err}"));
            return parsed;
        }
    };
    let Some(proxies) = root.get("proxies").and_then(|v| v.as_sequence()) else {
        parsed.warnings.push("YAML 中没有 proxies 列表".into());
        return parsed;
    };
    let mut name_to_id: BTreeMap<String, String> = BTreeMap::new();
    for entry in proxies {
        match parse_clash_proxy(entry) {
            Ok(node) => {
                name_to_id.insert(node.name.clone(), node.id.clone());
                parsed.nodes.push(node);
            }
            Err(reason) => parsed.warnings.push(reason),
        }
    }
    if let Some(groups) = root.get("proxy-groups").and_then(|v| v.as_sequence()) {
        for group in groups {
            let name = yaml_str(group, "name").unwrap_or_default();
            let kind = yaml_str(group, "type")
                .and_then(|t| GroupKind::parse(&t))
                .unwrap_or(GroupKind::Selector);
            let mut members = Vec::new();
            if let Some(list) = group.get("proxies").and_then(|v| v.as_sequence()) {
                for member in list {
                    if let Some(name) = member.as_str() {
                        if name == "DIRECT" || name == "REJECT" || name == "PASS" {
                            continue;
                        }
                        if name_to_id.contains_key(name) {
                            members.push(name.to_string());
                        }
                    }
                }
            }
            if !name.is_empty() && !members.is_empty() {
                let url = yaml_str(group, "url").filter(|s| !s.trim().is_empty());
                let interval_secs = yaml_str(group, "interval")
                    .and_then(|s| crate::config_import::parse_duration_secs(&s))
                    .map(|secs| secs.max(30));
                let tolerance_ms = group
                    .get("tolerance")
                    .and_then(|v| v.as_u64())
                    .map(|v| v.min(u32::MAX as u64) as u32);
                parsed.groups.push(ParsedGroup {
                    name,
                    kind,
                    members,
                    default_member: None,
                    url,
                    interval_secs,
                    tolerance_ms,
                });
            }
        }
    }
    parsed
}

pub(crate) fn parse_clash_proxy(value: &Value) -> std::result::Result<Node, String> {
    let name = yaml_str(value, "name").unwrap_or_else(|| "未命名节点".into());
    let proxy_type = yaml_str(value, "type").unwrap_or_default();
    let plugin_name = yaml_str(value, "plugin");
    let plugin_is_stls = proxy_type.eq_ignore_ascii_case("ss")
        && plugin_name.as_deref().is_some_and(|p| {
            p.eq_ignore_ascii_case("shadow-tls") || p.eq_ignore_ascii_case("shadowtls")
        });
    let protocol = if plugin_is_stls {
        Protocol::Shadowtls
    } else {
        Protocol::parse(&proxy_type)
            .ok_or_else(|| format!("节点“{name}”类型 {proxy_type} 不支持"))?
    };
    let server = yaml_str(value, "server").ok_or_else(|| format!("节点“{name}”缺少 server"))?;
    let port = yaml_u16(value, "port").ok_or_else(|| format!("节点“{name}”缺少 port"))?;
    let mut node = Node::new(name.clone(), protocol, server, port);
    node.source = crate::model::NodeSource::Subscription;
    if let Some(udp) = yaml_bool(value, "udp") {
        node.udp = udp;
    }

    let stls_plugin_opts = plugin_is_stls.then(|| value.get("plugin-opts")).flatten();
    let tls_enabled = yaml_bool(value, "tls").unwrap_or(false)
        || plugin_is_stls
        || matches!(
            proxy_type.as_str(),
            "trojan" | "hysteria" | "hysteria2" | "tuic" | "anytls" | "naive" | "shadowtls"
        );
    let raw_fp = yaml_str(value, "fingerprint");
    let cert_sha256 = raw_fp
        .as_deref()
        .filter(|s| s.len() >= 32 || s.contains(':'))
        .map(str::to_string)
        .or_else(|| yaml_str(value, "cert-sha256"));
    let utls_fp = yaml_str(value, "client-fingerprint")
        .or_else(|| raw_fp.filter(|s| s.len() < 32 && !s.contains(':')));
    let ech_config = value.get("ech-opts").and_then(|ech| {
        if !yaml_bool(ech, "enable").unwrap_or(true) {
            return None;
        }
        yaml_str(ech, "config").or_else(|| {
            let lines = yaml_string_list(ech, "config");
            (!lines.is_empty()).then(|| lines.join("\n"))
        })
    });
    let ca_pem = yaml_str(value, "ca-str")
        .filter(|s| s.contains("BEGIN CERTIFICATE"))
        .or_else(|| yaml_str(value, "ca").filter(|s| s.contains("BEGIN CERTIFICATE")));
    node.tls = TlsOptions {
        enabled: tls_enabled,
        server_name: yaml_str(value, "servername")
            .or_else(|| yaml_str(value, "sni"))
            .or_else(|| yaml_str(value, "server-name"))
            .or_else(|| stls_plugin_opts.and_then(|o| yaml_str(o, "host"))),
        insecure: yaml_bool(value, "skip-cert-verify").unwrap_or(false),
        alpn: yaml_string_list(value, "alpn"),
        fingerprint: utls_fp,
        ech_config,
        ca_pem,
        cert_sha256: cert_sha256.into_iter().collect(),
        reality: value.get("reality-opts").and_then(|ro| {
            yaml_str(ro, "public-key").map(|public_key| RealityOptions {
                public_key,
                short_id: yaml_str(ro, "short-id").unwrap_or_default(),
                spider_x: yaml_str(ro, "spider-x"),
                mldsa65_verify: yaml_str(ro, "mldsa65-verify").or_else(|| yaml_str(ro, "pqv")),
            })
        }),
    };

    if let Some(smux) = value.get("smux")
        && yaml_bool(smux, "enabled").unwrap_or(false)
    {
        let proto = yaml_str(smux, "protocol")
            .and_then(|s| crate::model::MultiplexProtocol::parse(&s))
            .unwrap_or_default();
        let brutal = smux
            .get("brutal-opts")
            .filter(|b| yaml_bool(b, "enabled").unwrap_or(false));
        node.multiplex = crate::model::MultiplexOptions {
            enabled: true,
            protocol: proto,
            max_connections: smux
                .get("max-connections")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok()),
            min_streams: smux
                .get("min-streams")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok()),
            max_streams: smux
                .get("max-streams")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok()),
            padding: yaml_bool(smux, "padding").unwrap_or(false),
            brutal_up_mbps: brutal
                .and_then(|b| b.get("up").and_then(Value::as_u64))
                .and_then(|v| u32::try_from(v).ok()),
            brutal_down_mbps: brutal
                .and_then(|b| b.get("down").and_then(Value::as_u64))
                .and_then(|v| u32::try_from(v).ok()),
            ..Default::default()
        };
    }

    match protocol {
        Protocol::Vmess => {
            node.credentials.uuid = yaml_str(value, "uuid");
            node.credentials.method = yaml_str(value, "cipher");
            node.credentials.alter_id = yaml_u16(value, "alterId").unwrap_or(0) as u32;
        }
        Protocol::Vless => {
            node.credentials.uuid = yaml_str(value, "uuid");
            node.credentials.flow = yaml_str(value, "flow");
            node.credentials.vless_encryption =
                yaml_str(value, "encryption").filter(|v| !v.eq_ignore_ascii_case("none"));
        }
        Protocol::Trojan | Protocol::Anytls => {
            node.credentials.password = yaml_str(value, "password")
        }
        Protocol::Shadowsocks => {
            node.credentials.method = yaml_str(value, "cipher");
            node.credentials.password = yaml_str(value, "password");
            node.credentials.plugin = plugin_name;
            node.udp_over_tcp = yaml_bool(value, "udp-over-tcp").unwrap_or(false);
        }
        Protocol::Shadowtls => {
            if let Some(opts) = stls_plugin_opts {
                node.credentials.password = yaml_str(opts, "password");
                node.credentials.shadowtls = Some(crate::model::ShadowtlsOptions {
                    inner_protocol: Some(crate::model::ShadowtlsInnerProtocol::Shadowsocks),
                    inner_method: yaml_str(value, "cipher"),
                    inner_password: yaml_str(value, "password"),
                    ..Default::default()
                });
            } else {
                node.credentials.password = yaml_str(value, "password");
                node.credentials.shadowtls = Some(crate::model::ShadowtlsOptions::default());
            }
        }
        Protocol::Hysteria => {
            node.credentials.password = yaml_str(value, "auth-str")
                .or_else(|| yaml_str(value, "auth_str"))
                .or_else(|| yaml_str(value, "auth"));
            if let Some(obfs) = yaml_str(value, "obfs").filter(|s| !s.is_empty()) {
                node.credentials.obfs = Some("xplus".into());
                node.credentials.obfs_password = Some(obfs);
            }
            let ports_raw = if let Some(s) = yaml_str(value, "ports") {
                s.split(',').map(str::to_string).collect::<Vec<_>>()
            } else {
                yaml_string_list(value, "ports")
            };
            node.credentials.server_ports = ports_raw
                .iter()
                .filter_map(|p| crate::model::Credentials::normalize_port_hop(p))
                .collect();
            node.credentials.hop_interval_secs = yaml_u16(value, "hop-interval")
                .map(u32::from)
                .filter(|v| *v > 0);
            node.credentials.up_mbps = yaml_str(value, "up")
                .or_else(|| {
                    value
                        .get("up")
                        .and_then(Value::as_u64)
                        .map(|n| n.to_string())
                })
                .and_then(|s| super::links::parse_bandwidth_mbps(&s));
            node.credentials.down_mbps = yaml_str(value, "down")
                .or_else(|| {
                    value
                        .get("down")
                        .and_then(Value::as_u64)
                        .map(|n| n.to_string())
                })
                .and_then(|s| super::links::parse_bandwidth_mbps(&s));
        }
        Protocol::Hysteria2 => {
            node.credentials.password =
                yaml_str(value, "password").or_else(|| yaml_str(value, "auth"));
            node.credentials.obfs = yaml_str(value, "obfs");
            node.credentials.obfs_password = yaml_str(value, "obfs-password");
            let ports_raw = if let Some(s) = yaml_str(value, "ports") {
                s.split(',').map(str::to_string).collect::<Vec<_>>()
            } else {
                yaml_string_list(value, "ports")
            };
            node.credentials.server_ports = ports_raw
                .iter()
                .filter_map(|p| crate::model::Credentials::normalize_port_hop(p))
                .collect();
            node.credentials.hop_interval_secs = yaml_u16(value, "hop-interval")
                .map(u32::from)
                .or_else(|| {
                    yaml_str(value, "hop-interval")
                        .and_then(|s| s.trim().trim_end_matches('s').parse::<u32>().ok())
                })
                .filter(|v| *v > 0);
            node.credentials.up_mbps = yaml_str(value, "up")
                .or_else(|| {
                    value
                        .get("up")
                        .and_then(Value::as_u64)
                        .map(|n| n.to_string())
                })
                .and_then(|s| super::links::parse_bandwidth_mbps(&s));
            node.credentials.down_mbps = yaml_str(value, "down")
                .or_else(|| {
                    value
                        .get("down")
                        .and_then(Value::as_u64)
                        .map(|n| n.to_string())
                })
                .and_then(|s| super::links::parse_bandwidth_mbps(&s));
        }
        Protocol::Tuic => {
            node.credentials.uuid = yaml_str(value, "uuid");
            node.credentials.password = yaml_str(value, "password");
            node.credentials.congestion_control = yaml_str(value, "congestion-controller");
            node.credentials.udp_relay_mode = yaml_str(value, "udp-relay-mode");
        }
        Protocol::Naive => {
            node.credentials.username = yaml_str(value, "username");
            node.credentials.password = yaml_str(value, "password");
            node.credentials.naive = Some(crate::model::NaiveOptions {
                quic: yaml_bool(value, "quic").unwrap_or(false),
                ..Default::default()
            });
            node.udp_over_tcp = yaml_bool(value, "udp-over-tcp").unwrap_or(false);
        }
        Protocol::Ssh => {
            node.credentials.username =
                yaml_str(value, "username").or_else(|| yaml_str(value, "user"));
            node.credentials.password = yaml_str(value, "password");
            let ssh = crate::model::SshOptions {
                private_key: yaml_str(value, "private-key"),
                private_key_passphrase: yaml_str(value, "private-key-passphrase"),
                host_key: yaml_string_list(value, "host-key"),
                host_key_algorithms: yaml_string_list(value, "host-key-algorithms"),
                client_version: yaml_str(value, "client-version"),
                ..Default::default()
            };
            if ssh != Default::default() {
                node.credentials.ssh = Some(ssh);
            }
        }
        Protocol::Snell => {
            node.credentials.password =
                yaml_str(value, "psk").or_else(|| yaml_str(value, "password"));
            let obfs = value.get("obfs-opts");
            node.credentials.snell = Some(crate::model::SnellOptions {
                version: yaml_u16(value, "version").map(|v| v as u8).unwrap_or(4),
                obfs_mode: obfs.and_then(|o| yaml_str(o, "mode")),
                obfs_host: obfs.and_then(|o| yaml_str(o, "host")),
                ..Default::default()
            });
        }
        Protocol::Masque => {
            node.credentials.masque = Some(crate::model::MasqueOptions {
                path: yaml_str(value, "path"),
                version: yaml_u16(value, "version").map(|v| v as u8),
                disable_version_fallback: yaml_bool(value, "disable-version-fallback")
                    .unwrap_or(false),
                ..Default::default()
            });
        }
        Protocol::Socks => {
            node.credentials.username = yaml_str(value, "username");
            node.credentials.password = yaml_str(value, "password");
            node.udp_over_tcp = yaml_bool(value, "udp-over-tcp").unwrap_or(false);
        }
        Protocol::Http => {
            node.credentials.username = yaml_str(value, "username");
            node.credentials.password = yaml_str(value, "password");
        }
        Protocol::Openvpn | Protocol::Openconnect => {
            return Err("OpenVPN / OpenConnect 请使用 OpenVPN 配置或 sing-box JSON 导入".into());
        }
        Protocol::Chain => {
            return Err("订阅中不支持直接导入代理链协议".into());
        }
        Protocol::Wireguard => {
            let mut addresses = Vec::new();
            for (key, prefix) in [("ip", 32), ("ipv6", 128)] {
                if let Some(ip) = yaml_str(value, key) {
                    addresses.push(if ip.contains('/') {
                        ip
                    } else {
                        format!("{ip}/{prefix}")
                    });
                }
            }
            let reserved: Vec<u8> = match value.get("reserved") {
                Some(v) => serde_yaml::from_value(v.clone())
                    .map_err(|_| "WireGuard reserved 格式无效".to_string())?,
                None => Vec::new(),
            };
            let wg = crate::model::WireguardOptions {
                private_key: yaml_str(value, "private-key").unwrap_or_default(),
                public_key: yaml_str(value, "public-key").unwrap_or_default(),
                pre_shared_key: yaml_str(value, "pre-shared-key").unwrap_or_default(),
                addresses,
                mtu: yaml_u16(value, "mtu").unwrap_or(1408),
                allowed_ips: match yaml_string_list(value, "allowed-ips") {
                    v if v.is_empty() => vec!["0.0.0.0/0".into(), "::/0".into()],
                    v => v,
                },
                reserved: if reserved.is_empty() {
                    [0; 3]
                } else {
                    reserved
                        .try_into()
                        .map_err(|_| "WireGuard reserved 必须包含三个字节".to_string())?
                },
            };
            wg.validate().map_err(|e| e.to_string())?;
            node.credentials.wireguard = Some(wg);
        }
    }

    if protocol == Protocol::Anytls {
        node.credentials.anytls = Some(crate::model::AnytlsOptions {
            idle_session_check_interval: yaml_str(value, "idle-session-check-interval").map(|v| {
                if v.parse::<u64>().is_ok() {
                    format!("{v}s")
                } else {
                    v
                }
            }),
            idle_session_timeout: yaml_str(value, "idle-session-timeout").map(|v| {
                if v.parse::<u64>().is_ok() {
                    format!("{v}s")
                } else {
                    v
                }
            }),
            min_idle_session: yaml_str(value, "min-idle-session").and_then(|v| v.parse().ok()),
        });
    }
    let network = yaml_str(value, "network")
        .unwrap_or_else(|| "tcp".into())
        .to_ascii_lowercase();
    let ws = value.get("ws-opts");
    let grpc = value.get("grpc-opts");
    node.transport = match network.as_str() {
        "ws" => {
            let raw_path = ws
                .and_then(|w| yaml_str(w, "path"))
                .unwrap_or_else(|| "/".into());
            let (clean_path, extracted_ed) =
                crate::adapters::singbox::extract_ws_early_data(&raw_path);
            let max_early_data = ws
                .and_then(|w| w.get("max-early-data"))
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .filter(|v| *v > 0)
                .or(extracted_ed);
            let early_data_header_name = ws
                .and_then(|w| yaml_str(w, "early-data-header-name"))
                .or_else(|| max_early_data.map(|_| "Sec-WebSocket-Protocol".into()));
            let mut headers = BTreeMap::new();
            let host = ws
                .and_then(|w| w.get("headers"))
                .and_then(|h| yaml_str(h, "Host").or_else(|| yaml_str(h, "host")));
            if let Some(h) = &host {
                headers.insert("Host".into(), h.clone());
            }
            Transport::WebSocket {
                path: if clean_path.is_empty() {
                    "/".into()
                } else {
                    clean_path
                },
                host,
                headers,
                max_early_data,
                early_data_header_name,
            }
        }
        "grpc" => Transport::Grpc {
            service_name: grpc
                .and_then(|g| yaml_str(g, "grpc-service-name"))
                .unwrap_or_default(),
        },
        "h2" | "http" => Transport::Http2 {
            path: value
                .get("h2-opts")
                .and_then(|o| yaml_str(o, "path"))
                .unwrap_or_else(|| "/".into()),
            host: value.get("h2-opts").and_then(|o| yaml_str(o, "host")),
        },
        "httpupgrade" => Transport::HttpUpgrade {
            path: value
                .get("http-opts")
                .and_then(|o| yaml_str(o, "path"))
                .unwrap_or_else(|| "/".into()),
            host: value.get("http-opts").and_then(|o| yaml_str(o, "host")),
        },
        "xhttp" | "splithttp" => {
            let opts = value
                .get("xhttp-opts")
                .or_else(|| value.get("splithttp-opts"));
            let path = opts
                .and_then(|o| yaml_str(o, "path"))
                .unwrap_or_else(|| "/".into());
            let host = opts.and_then(|o| yaml_str(o, "host"));
            let mode = opts
                .and_then(|o| yaml_str(o, "mode"))
                .and_then(|m| crate::model::XhttpMode::parse(&m))
                .unwrap_or_default();
            let mut headers = BTreeMap::new();
            if let Some(map) = opts
                .and_then(|o| o.get("headers"))
                .and_then(Value::as_mapping)
            {
                for (k, v) in map {
                    if let (Some(k), Some(v)) = (k.as_str(), v.as_str()) {
                        headers.insert(k.to_string(), v.to_string());
                    }
                }
            }
            Transport::Xhttp {
                path,
                host,
                mode,
                headers,
                extra: None,
            }
        }
        "quic" => Transport::Quic,
        _ => Transport::Tcp,
    };
    Ok(node)
}

pub fn parse_sip008(value: &serde_json::Value) -> ParsedSubscription {
    let mut parsed = ParsedSubscription {
        format: SourceFormat::Sip008,
        ..Default::default()
    };
    let Some(servers) = value.get("servers").and_then(|v| v.as_array()) else {
        parsed.warnings.push("SIP008 缺少 servers 数组".into());
        return parsed;
    };
    for server in servers {
        let name = server
            .get("remarks")
            .and_then(|v| v.as_str())
            .or_else(|| server.get("id").and_then(|v| v.as_str()))
            .unwrap_or("SIP008");
        let Some(host) = server.get("server").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(port) = server.get("server_port").and_then(|v| v.as_u64()) else {
            continue;
        };
        if port > u16::MAX as u64 {
            continue;
        }
        let mut node = Node::new(name, Protocol::Shadowsocks, host, port as u16);
        node.credentials.method = server
            .get("method")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        node.credentials.password = server
            .get("password")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        node.credentials.plugin = server
            .get("plugin")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        node.credentials.plugin_opts = server
            .get("plugin_opts")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        node.source = crate::model::NodeSource::Subscription;
        parsed.nodes.push(node);
    }
    if parsed.nodes.is_empty() {
        parsed.warnings.push("SIP008 中没有有效节点".into());
    }
    parsed
}

fn parse_wireguard_json(value: &serde_json::Value) -> crate::Result<Node> {
    let peer = match value.get("peers").and_then(|v| v.as_array()) {
        Some(peers) if peers.len() == 1 => &peers[0],
        Some(_) => {
            return Err(crate::Error::config(
                "WireGuard 节点仅支持单个对端，请拆分后导入",
            ));
        }
        None => value,
    };
    let string = |v: &serde_json::Value, key: &str| {
        v.get(key)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string()
    };
    let list = |v: &serde_json::Value, key: &str| -> Vec<String> {
        match v.get(key) {
            Some(serde_json::Value::String(s)) => vec![s.clone()],
            Some(serde_json::Value::Array(a)) => a
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
            _ => vec![],
        }
    };
    let endpoint = value.get("address").is_some();
    let host = string(peer, if endpoint { "address" } else { "server" });
    let port = peer
        .get(if endpoint { "port" } else { "server_port" })
        .and_then(|v| v.as_u64())
        .and_then(|v| u16::try_from(v).ok())
        .filter(|p| *p > 0)
        .ok_or_else(|| crate::Error::config("WireGuard 对端端口无效"))?;
    if host.is_empty() {
        return Err(crate::Error::config("WireGuard 缺少对端地址"));
    }
    let mut node = Node::new(string(value, "tag"), Protocol::Wireguard, host, port);
    let defaults = crate::model::WireguardOptions::default();
    let allowed = list(peer, "allowed_ips");
    let wg = crate::model::WireguardOptions {
        private_key: string(value, "private_key"),
        public_key: string(
            peer,
            if endpoint {
                "public_key"
            } else {
                "peer_public_key"
            },
        ),
        pre_shared_key: string(peer, "pre_shared_key"),
        addresses: list(value, if endpoint { "address" } else { "local_address" }),
        allowed_ips: if allowed.is_empty() {
            defaults.allowed_ips
        } else {
            allowed
        },
        mtu: match value.get("mtu") {
            Some(v) => v
                .as_u64()
                .and_then(|v| v.try_into().ok())
                .ok_or_else(|| crate::Error::config("WireGuard MTU 无效"))?,
            None => defaults.mtu,
        },
        reserved: match peer.get("reserved") {
            Some(v) => serde_json::from_value(v.clone())
                .map_err(|_| crate::Error::config("WireGuard reserved 必须包含三个字节"))?,
            None => [0; 3],
        },
    };
    wg.validate()?;
    node.credentials.wireguard = Some(wg);
    Ok(node)
}

pub(crate) fn parse_singbox_outbound(
    outbound: &serde_json::Value,
) -> Option<std::result::Result<Node, String>> {
    let outbound_type = outbound.get("type").and_then(|v| v.as_str())?;
    if matches!(
        outbound_type,
        "selector" | "urltest" | "direct" | "block" | "dns"
    ) {
        return None;
    }
    let Some(protocol) = Protocol::parse(outbound_type)
        .or_else(|| (outbound_type == "masque-client").then_some(Protocol::Masque))
    else {
        return Some(Err(format!("出站类型 {outbound_type} 不支持")));
    };
    if protocol.is_vpn() {
        return Some(
            crate::adapters::singbox::vpn::parse(outbound).map_err(|error| error.to_string()),
        );
    }
    if protocol == Protocol::Wireguard {
        return Some(parse_wireguard_json(outbound).map_err(|err| err.to_string()));
    }
    let anytls = if protocol == Protocol::Anytls {
        Some(crate::model::AnytlsOptions {
            idle_session_check_interval: outbound
                .get("idle_session_check_interval")
                .and_then(|v| v.as_str())
                .map(str::to_owned),
            idle_session_timeout: outbound
                .get("idle_session_timeout")
                .and_then(|v| v.as_str())
                .map(str::to_owned),
            min_idle_session: outbound
                .get("min_idle_session")
                .and_then(|v| v.as_u64())
                .and_then(|v| v.try_into().ok()),
        })
    } else {
        None
    };
    let name = outbound
        .get("tag")
        .and_then(|v| v.as_str())
        .unwrap_or(outbound_type);
    let Some(host) = outbound.get("server").and_then(|v| v.as_str()) else {
        return Some(Err(format!("节点“{name}”缺少 server")));
    };
    let Some(port) = outbound
        .get("server_port")
        .and_then(|v| v.as_u64())
        .and_then(|v| u16::try_from(v).ok())
        .filter(|p| *p > 0)
    else {
        return Some(Err(format!("节点“{name}”缺少有效 server_port")));
    };
    let mut node = Node::new(name, protocol, host, port);
    node.credentials.anytls = anytls;
    node.source = crate::model::NodeSource::Subscription;
    if outbound
        .get("network")
        .and_then(|v| v.as_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("tcp"))
    {
        node.udp = false;
    }
    let string = |key: &str| {
        outbound
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::to_string)
    };
    match protocol {
        Protocol::Vmess | Protocol::Vless => {
            node.credentials.uuid = string("uuid");
            node.credentials.flow = string("flow");
            if protocol == Protocol::Vmess {
                node.credentials.method = string("security");
            }
            node.credentials.alter_id = outbound
                .get("alter_id")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32;
        }
        Protocol::Trojan | Protocol::Anytls => {
            node.credentials.password = string("password");
        }
        Protocol::Hysteria2 => {
            node.credentials.password = string("password");
            node.credentials.obfs = outbound
                .get("obfs")
                .and_then(|o| o.get("type"))
                .and_then(|v| v.as_str())
                .map(str::to_string);
            node.credentials.obfs_password = outbound
                .get("obfs")
                .and_then(|o| o.get("password"))
                .and_then(|v| v.as_str())
                .map(str::to_string);
            match outbound.get("server_ports") {
                Some(serde_json::Value::String(s)) => {
                    node.credentials.server_ports = s
                        .split(',')
                        .filter_map(crate::model::Credentials::normalize_port_hop)
                        .map(collapse_equal_port_hop)
                        .collect();
                }
                Some(serde_json::Value::Array(arr)) => {
                    node.credentials.server_ports = arr
                        .iter()
                        .filter_map(|v| v.as_str())
                        .filter_map(crate::model::Credentials::normalize_port_hop)
                        .map(collapse_equal_port_hop)
                        .collect();
                }
                _ => {}
            }
            node.credentials.hop_interval_secs = outbound
                .get("hop_interval")
                .and_then(|v| v.as_str())
                .and_then(|s| s.trim().trim_end_matches('s').parse::<u32>().ok())
                .filter(|v| *v > 0);
            node.credentials.up_mbps = outbound
                .get("up_mbps")
                .and_then(|v| v.as_u64())
                .and_then(|v| u32::try_from(v).ok())
                .filter(|v| *v > 0);
            node.credentials.down_mbps = outbound
                .get("down_mbps")
                .and_then(|v| v.as_u64())
                .and_then(|v| u32::try_from(v).ok())
                .filter(|v| *v > 0);
        }
        Protocol::Hysteria => {
            node.credentials.password = string("auth_str").or_else(|| string("auth"));
            if let Some(obfs) = string("obfs").filter(|s| !s.is_empty()) {
                node.credentials.obfs = Some("xplus".into());
                node.credentials.obfs_password = Some(obfs);
            }
            node.credentials.up_mbps = outbound
                .get("up_mbps")
                .and_then(|v| v.as_u64())
                .and_then(|v| u32::try_from(v).ok())
                .filter(|v| *v > 0);
            node.credentials.down_mbps = outbound
                .get("down_mbps")
                .and_then(|v| v.as_u64())
                .and_then(|v| u32::try_from(v).ok())
                .filter(|v| *v > 0);
        }
        Protocol::Shadowsocks => {
            node.credentials.method = string("method");
            node.credentials.password = string("password");
            node.credentials.plugin = string("plugin");
            node.credentials.plugin_opts = string("plugin_opts");
            node.udp_over_tcp = parse_singbox_uot(outbound.get("udp_over_tcp"));
        }
        Protocol::Tuic => {
            node.credentials.uuid = string("uuid");
            node.credentials.password = string("password");
            node.credentials.congestion_control = string("congestion_control");
            node.credentials.udp_relay_mode = string("udp_relay_mode");
        }
        Protocol::Shadowtls => {
            node.credentials.password = string("password");
            node.credentials.shadowtls = Some(crate::model::ShadowtlsOptions::default());
        }
        Protocol::Naive => {
            node.credentials.username = string("username");
            node.credentials.password = string("password");
            let mut extra_headers = BTreeMap::new();
            if let Some(map) = outbound.get("extra_headers").and_then(|v| v.as_object()) {
                for (k, v) in map {
                    if let Some(s) = v.as_str() {
                        extra_headers.insert(k.clone(), s.to_string());
                    }
                }
            }
            let naive = crate::model::NaiveOptions {
                quic: outbound
                    .get("quic")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                quic_congestion_control: string("quic_congestion_control"),
                insecure_concurrency: outbound
                    .get("insecure_concurrency")
                    .and_then(|v| v.as_u64())
                    .and_then(|v| u32::try_from(v).ok())
                    .filter(|v| *v > 0),
                extra_headers,
            };
            if naive != Default::default() {
                node.credentials.naive = Some(naive);
            }
            node.udp_over_tcp = parse_singbox_uot(outbound.get("udp_over_tcp"));
        }
        Protocol::Ssh => {
            node.credentials.username = string("user").or_else(|| string("username"));
            node.credentials.password = string("password");
            let list = |key: &str| {
                outbound
                    .get(key)
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(str::to_string))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            };
            let ssh = crate::model::SshOptions {
                private_key: match outbound.get("private_key") {
                    Some(serde_json::Value::String(s)) => Some(s.clone()),
                    Some(serde_json::Value::Array(arr)) => {
                        let lines: Vec<&str> = arr.iter().filter_map(|v| v.as_str()).collect();
                        (!lines.is_empty()).then(|| lines.join("\n"))
                    }
                    _ => None,
                },
                private_key_passphrase: string("private_key_passphrase"),
                host_key: list("host_key"),
                host_key_algorithms: list("host_key_algorithms"),
                client_version: string("client_version"),
            };
            if ssh != Default::default() {
                node.credentials.ssh = Some(ssh);
            }
        }
        Protocol::Snell => {
            node.credentials.password = string("psk").or_else(|| string("password"));
            let obfs = outbound.get("obfs");
            node.credentials.snell = Some(crate::model::SnellOptions {
                version: outbound
                    .get("version")
                    .and_then(|v| v.as_u64())
                    .and_then(|v| u8::try_from(v).ok())
                    .unwrap_or(4),
                obfs_mode: obfs
                    .and_then(|o| o.get("type").or_else(|| o.get("mode")))
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                obfs_host: obfs
                    .and_then(|o| o.get("host"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                ..Default::default()
            });
        }
        Protocol::Masque => {
            let mut headers = BTreeMap::new();
            if let Some(map) = outbound.get("headers").and_then(|v| v.as_object()) {
                for (k, v) in map {
                    if let Some(s) = v.as_str() {
                        headers.insert(k.clone(), s.to_string());
                    }
                }
            }
            let masque = crate::model::MasqueOptions {
                path: string("path"),
                version: outbound
                    .get("version")
                    .and_then(|v| v.as_u64())
                    .and_then(|v| u8::try_from(v).ok()),
                disable_version_fallback: outbound
                    .get("disable_version_fallback")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                headers,
                ..Default::default()
            };
            node.credentials.masque = Some(masque);
        }
        Protocol::Socks => {
            node.credentials.username = string("username");
            node.credentials.password = string("password");
            node.udp_over_tcp = parse_singbox_uot(outbound.get("udp_over_tcp"));
        }
        Protocol::Http => {
            node.credentials.username = string("username");
            node.credentials.password = string("password");
        }
        Protocol::Wireguard | Protocol::Openvpn | Protocol::Openconnect | Protocol::Chain => {}
    }
    if let Some(mux) = parse_singbox_multiplex(outbound.get("multiplex")) {
        node.multiplex = mux;
    }
    if let Some(tls) = outbound.get("tls") {
        node.tls.enabled = tls.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
        node.tls.server_name = tls
            .get("server_name")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        node.tls.insecure = tls
            .get("insecure")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        node.tls.alpn = tls
            .get("alpn")
            .and_then(|v| v.as_array())
            .map(|list| {
                list.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(ech) = tls.get("ech")
            && ech.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true)
        {
            node.tls.ech_config = match ech.get("config") {
                Some(serde_json::Value::String(s)) => {
                    (!s.trim().is_empty()).then(|| s.trim().to_string())
                }
                Some(serde_json::Value::Array(arr)) => {
                    let lines: Vec<&str> = arr.iter().filter_map(|v| v.as_str()).collect();
                    (!lines.is_empty()).then(|| lines.join("\n"))
                }
                _ => None,
            };
        }
        node.tls.ca_pem = match tls.get("certificate") {
            Some(serde_json::Value::String(s)) => {
                (!s.trim().is_empty()).then(|| s.trim().to_string())
            }
            Some(serde_json::Value::Array(arr)) => {
                let lines: Vec<&str> = arr.iter().filter_map(|v| v.as_str()).collect();
                (!lines.is_empty()).then(|| lines.join("\n"))
            }
            _ => None,
        };
        node.tls.cert_sha256 = match tls.get("certificate_public_key_sha256") {
            Some(serde_json::Value::String(s)) if !s.trim().is_empty() => {
                vec![s.trim().to_string()]
            }
            Some(serde_json::Value::Array(arr)) => arr
                .iter()
                .filter_map(|v| v.as_str().map(str::trim))
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        };
        if tls
            .get("fragment")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
            || tls
                .get("record_fragment")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        {
            let record_fragment = tls
                .get("record_fragment")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            node.fragment = crate::model::FragmentOptions {
                enabled: tls
                    .get("fragment")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(record_fragment),
                record_fragment,
                ..Default::default()
            };
        }
        if let Some(utls) = tls.get("utls")
            && utls
                .get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(true)
        {
            node.tls.fingerprint = utls
                .get("fingerprint")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string);
        }
        if let Some(reality) = tls.get("reality")
            && reality
                .get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(true)
        {
            node.tls.reality = reality
                .get("public_key")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(|public_key| RealityOptions {
                    public_key: public_key.to_string(),
                    short_id: reality
                        .get("short_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string(),
                    ..Default::default()
                });
        }
    }
    if let Some(transport) = outbound.get("transport") {
        let transport_type = transport
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("tcp");
        node.transport = match transport_type {
            "ws" => {
                let mut headers = BTreeMap::new();
                let mut host = None;
                if let Some(map) = transport.get("headers").and_then(|v| v.as_object()) {
                    for (k, v) in map {
                        if let Some(v) = v.as_str() {
                            if k.eq_ignore_ascii_case("host") {
                                if !v.trim().is_empty() {
                                    host = Some(v.to_string());
                                }
                            } else {
                                headers.insert(k.clone(), v.to_string());
                            }
                        }
                    }
                }
                let (clean_path, extracted_ed) = crate::adapters::singbox::extract_ws_early_data(
                    transport
                        .get("path")
                        .and_then(|v| v.as_str())
                        .unwrap_or("/"),
                );
                let max_early_data = transport
                    .get("max_early_data")
                    .and_then(|v| v.as_u64())
                    .and_then(|v| u32::try_from(v).ok())
                    .filter(|v| *v > 0)
                    .or(extracted_ed);
                let early_data_header_name = transport
                    .get("early_data_header_name")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| max_early_data.map(|_| "Sec-WebSocket-Protocol".into()));
                Transport::WebSocket {
                    path: if clean_path.is_empty() {
                        "/".into()
                    } else {
                        clean_path
                    },
                    host,
                    headers,
                    max_early_data,
                    early_data_header_name,
                }
            }
            "grpc" => Transport::Grpc {
                service_name: transport
                    .get("service_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .into(),
            },
            "http" | "h2" => Transport::Http2 {
                path: transport
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("/")
                    .into(),
                host: transport
                    .get("host")
                    .and_then(|v| {
                        v.as_str()
                            .or_else(|| v.as_array().and_then(|a| a.first()?.as_str()))
                    })
                    .map(str::to_string),
            },
            "httpupgrade" => Transport::HttpUpgrade {
                path: transport
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("/")
                    .into(),
                host: transport
                    .get("host")
                    .and_then(|v| {
                        v.as_str()
                            .or_else(|| v.as_array().and_then(|a| a.first()?.as_str()))
                    })
                    .or_else(|| {
                        transport
                            .get("headers")
                            .and_then(|h| h.as_object())
                            .and_then(|m| {
                                m.iter()
                                    .find(|(k, _)| k.eq_ignore_ascii_case("host"))
                                    .and_then(|(_, v)| v.as_str())
                            })
                    })
                    .map(str::to_string),
            },
            "quic" => Transport::Quic,
            _ => Transport::Tcp,
        };
    }
    Some(Ok(node))
}

pub(crate) fn parse_fused_singbox_shadowtls(
    inner: &serde_json::Value,
    stls: &serde_json::Value,
) -> Option<std::result::Result<Node, String>> {
    let inner_type = inner.get("type").and_then(|v| v.as_str())?;
    let mut node = match parse_singbox_outbound(stls)? {
        Ok(node) => node,
        Err(err) => return Some(Err(err)),
    };
    if let Some(tag) = inner
        .get("tag")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        node.name = tag.to_string();
    }
    if let Some(mux) = parse_singbox_multiplex(inner.get("multiplex")) {
        node.multiplex = mux;
    }
    let stls_opts = node
        .credentials
        .shadowtls
        .get_or_insert_with(crate::model::ShadowtlsOptions::default);
    match inner_type {
        "shadowsocks" => {
            stls_opts.inner_protocol = Some(crate::model::ShadowtlsInnerProtocol::Shadowsocks);
            stls_opts.inner_method = inner
                .get("method")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            stls_opts.inner_password = inner
                .get("password")
                .and_then(|v| v.as_str())
                .map(str::to_string);
        }
        "vmess" => {
            stls_opts.inner_protocol = Some(crate::model::ShadowtlsInnerProtocol::Vmess);
            stls_opts.inner_uuid = inner
                .get("uuid")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            stls_opts.inner_method = inner
                .get("security")
                .and_then(|v| v.as_str())
                .map(str::to_string);
        }
        _ => return None,
    }
    Some(Ok(node))
}

fn parse_singbox_multiplex(
    value: Option<&serde_json::Value>,
) -> Option<crate::model::MultiplexOptions> {
    let mux = value?;
    if !mux
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return None;
    }
    let protocol = mux
        .get("protocol")
        .and_then(|v| v.as_str())
        .and_then(crate::model::MultiplexProtocol::parse)
        .unwrap_or_default();
    let brutal = mux
        .get("brutal")
        .filter(|b| b.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false));
    Some(crate::model::MultiplexOptions {
        enabled: true,
        protocol,
        max_connections: mux
            .get("max_connections")
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok()),
        min_streams: mux
            .get("min_streams")
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok()),
        max_streams: mux
            .get("max_streams")
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok()),
        padding: mux
            .get("padding")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        brutal_up_mbps: brutal
            .and_then(|b| b.get("up_mbps"))
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok()),
        brutal_down_mbps: brutal
            .and_then(|b| b.get("down_mbps"))
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok()),
        ..Default::default()
    })
}

fn parse_singbox_uot(value: Option<&serde_json::Value>) -> bool {
    match value {
        Some(serde_json::Value::Bool(enabled)) => *enabled,
        Some(serde_json::Value::Object(obj)) => obj
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        _ => false,
    }
}

fn collapse_equal_port_hop(norm: String) -> String {
    if let Some((a, b)) = norm.split_once(':')
        && a == b
    {
        return a.to_string();
    }
    norm
}

pub fn parse_singbox_json(value: &serde_json::Value) -> ParsedSubscription {
    let mut parsed = ParsedSubscription {
        format: SourceFormat::SingBoxJson,
        ..Default::default()
    };
    let has_outbounds = ["outbounds", "endpoints"].into_iter().any(|key| {
        value
            .get(key)
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty())
    });
    let has_route_or_dns = value.get("route").is_some() || value.get("dns").is_some();
    if !has_outbounds && !has_route_or_dns {
        parsed
            .warnings
            .push("sing-box JSON 缺少 outbounds 数组".into());
        return parsed;
    }

    match crate::config_import::singbox::parse(value) {
        Ok(config) => {
            parsed.warnings = config.warnings;
            let raw_groups_by_tag: BTreeMap<&str, &serde_json::Value> = ["outbounds", "endpoints"]
                .into_iter()
                .filter_map(|key| value.get(key).and_then(|v| v.as_array()))
                .flatten()
                .filter(|item| {
                    matches!(
                        item.get("type").and_then(|v| v.as_str()),
                        Some("selector" | "urltest")
                    )
                })
                .filter_map(|item| {
                    item.get("tag")
                        .and_then(|v| v.as_str())
                        .map(|tag| (tag, item))
                })
                .collect();
            if let Some(mut profile) = config.profiles.into_iter().next() {
                let mut node_name_by_id: BTreeMap<String, String> = BTreeMap::new();
                for node in &mut profile.nodes {
                    node.source = crate::model::NodeSource::Subscription;
                    node_name_by_id.insert(node.id.clone(), node.name.clone());
                }
                parsed.nodes = profile.nodes;

                for group in profile.groups {
                    parsed
                        .group_names_by_id
                        .insert(group.id.clone(), group.name.clone());
                    let members: Vec<String> = group
                        .members
                        .iter()
                        .filter_map(|id| node_name_by_id.get(id).cloned())
                        .collect();
                    if members.is_empty() {
                        continue;
                    }
                    let default_member = group
                        .selected
                        .as_deref()
                        .and_then(|id| node_name_by_id.get(id).cloned());
                    let raw_group = raw_groups_by_tag.get(group.name.as_str()).copied();
                    let has_interval = raw_group
                        .and_then(|g| g.get("interval"))
                        .and_then(|v| v.as_str())
                        .and_then(crate::config_import::parse_duration_secs)
                        .is_some();
                    let has_tolerance = raw_group
                        .and_then(|g| g.get("tolerance"))
                        .and_then(|v| v.as_u64())
                        .is_some();
                    parsed.groups.push(ParsedGroup {
                        name: group.name,
                        kind: group.kind,
                        members,
                        default_member,
                        url: group.url,
                        interval_secs: has_interval.then_some(group.interval_secs),
                        tolerance_ms: has_tolerance.then_some(group.tolerance_ms),
                    });
                }

                parsed.default_group = profile
                    .default_group
                    .as_deref()
                    .and_then(|id| parsed.group_names_by_id.get(id).cloned());
                parsed.routing = profile.routing;
                parsed.dns = profile.dns;
            }
        }
        Err(err) => {
            parsed.warnings.push(err.to_string());
        }
    }

    if !has_outbounds {
        parsed
            .warnings
            .push("sing-box JSON 缺少 outbounds 数组".into());
    } else if parsed.nodes.is_empty() {
        parsed
            .warnings
            .push("sing-box JSON 中没有可导入的节点".into());
    }
    parsed
}

fn yaml_str(value: &Value, key: &str) -> Option<String> {
    match value.get(key) {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        Some(Value::Bool(b)) => Some(b.to_string()),
        _ => None,
    }
}

fn yaml_u16(value: &Value, key: &str) -> Option<u16> {
    match value.get(key) {
        Some(Value::Number(n)) => n.as_u64().and_then(|v| u16::try_from(v).ok()),
        Some(Value::String(s)) => s.parse().ok(),
        _ => None,
    }
}

fn yaml_bool(value: &Value, key: &str) -> Option<bool> {
    match value.get(key) {
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::String(s)) => Some(truthy(s)),
        Some(Value::Number(n)) => Some(n.as_u64().unwrap_or(0) > 0),
        _ => None,
    }
}

fn yaml_string_list(value: &Value, key: &str) -> Vec<String> {
    match value.get(key) {
        Some(Value::Sequence(list)) => list
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        Some(Value::String(s)) => s
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn wireguard_clash_import_preserves_address_keys_and_numeric_reserved() {
        let key = crate::util::encode_base64(&[1; 32]);
        let yaml = format!(
            "proxies:\n- name: wg fixture\n  type: wireguard\n  server: 192.0.2.1\n  port: 51820\n  ip: 10.0.0.2\n  ipv6: fd00::2\n  private-key: {key}\n  public-key: {key}\n  pre-shared-key: {key}\n  reserved: [1, 2, 255]\n  allowed-ips: [10.0.0.0/8]\n"
        );
        let parsed = parse_subscription(&yaml);
        assert!(parsed.warnings.is_empty());
        let wg = parsed.nodes[0].credentials.wireguard.as_ref().unwrap();
        assert_eq!(wg.addresses, ["10.0.0.2/32", "fd00::2/128"]);
        assert_eq!(wg.reserved, [1, 2, 255]);
        assert_eq!(wg.allowed_ips, ["10.0.0.0/8"]);
        assert_eq!(wg.pre_shared_key, key);
    }

    #[test]
    fn anytls_imports_session_parameters_from_both_subscription_formats() {
        let clash = parse_subscription(
            "proxies:\n- {name: fixture, type: anytls, server: example.com, port: 443, password: fake, idle-session-check-interval: 20, idle-session-timeout: 40, min-idle-session: 3}",
        );
        let json = parse_subscription(
            r#"{"outbounds":[{"type":"anytls","tag":"fixture","server":"example.com","server_port":443,"password":"fake","idle_session_check_interval":"20s","idle_session_timeout":"40s","min_idle_session":3}]}"#,
        );
        assert_eq!(
            clash.nodes[0].credentials.anytls,
            json.nodes[0].credentials.anytls
        );
        assert_eq!(
            json.nodes[0]
                .credentials
                .anytls
                .as_ref()
                .unwrap()
                .min_idle_session,
            Some(3)
        );
    }

    #[test]
    fn imports_anytls_links_clash_and_singbox() {
        let sources = [
            "anytls://fake@example.com:443?sni=tls.example.com&insecure=1#test".to_string(),
            crate::util::encode_base64(b"anytls://fake@example.com:443?sni=tls.example.com&insecure=1#test"),
            "proxies:\n  - {name: test, type: anytls, server: example.com, port: 443, password: fake, sni: tls.example.com, skip-cert-verify: true}".to_string(),
            r#"{"outbounds":[{"type":"anytls","tag":"test","server":"example.com","server_port":443,"password":"fake","tls":{"enabled":true,"server_name":"tls.example.com","insecure":true}}]}"#.to_string(),
        ];
        for source in sources {
            let parsed = parse_subscription(&source);
            assert_eq!(parsed.nodes.len(), 1);
            let node = &parsed.nodes[0];
            assert_eq!(node.protocol, Protocol::Anytls);
            assert_eq!(node.credentials.password.as_deref(), Some("fake"));
            assert!(node.tls.enabled);
            assert!(node.tls.insecure);
            assert_eq!(node.tls.server_name.as_deref(), Some("tls.example.com"));
        }
    }

    use super::*;

    #[test]
    fn parses_base64_links() {
        let links = "vmess://eyJ2IjoiMiIsInBzIjoiQSIsImFkZCI6ImV4YW1wbGUuY29tIiwicG9ydCI6IjQ0MyIsImlkIjoiMTExMTExMTEtMjIyMi0zMzMzLTQ0NDQtNTU1NTU1NTU1NTU1IiwibmV0IjoicmF3IiwidGxzIjoidGxzIn0=\nvless://11111111-2222-3333-4444-555555555555@b.example.com:443?security=tls&sni=b.example.com#B";
        let encoded = crate::util::encode_base64(links.as_bytes());
        let parsed = parse_subscription(&encoded);
        assert_eq!(parsed.format, SourceFormat::Base64);
        assert_eq!(parsed.nodes.len(), 2);
    }

    #[test]
    fn mixed_clipboard_exports_preserve_order_and_skip_invalid_lines() {
        let v2rayn = "vless://00000000-0000-4000-8000-000000000001@node.example:443#First";
        let body = crate::util::encode_base64(
            b"auto:00000000-0000-4000-8000-000000000002@other.example:443",
        );
        let rocket = format!("shadowrocket://add/vmess://{body}?remarks=Second");
        let content = format!("\u{feff}{v2rayn}\r\n\r\n# comment\rbroken\r\n{rocket}\n");
        for input in [
            content.clone(),
            crate::util::encode_base64(content.as_bytes()),
        ] {
            let parsed = parse_subscription(&input);
            let names: Vec<_> = parsed.nodes.iter().map(|n| n.name.as_str()).collect();
            assert_eq!(names, ["First", "Second"]);
            assert_eq!(parsed.warnings, ["1 行无法解析，已跳过"]);
        }
    }

    #[test]
    fn parses_clash_yaml() {
        let yaml = r#"
proxies:
  - name: "香港 01"
    type: vmess
    server: hk.example.com
    port: 443
    uuid: 11111111-2222-3333-4444-555555555555
    alterId: 0
    cipher: auto
    tls: true
    servername: hk.example.com
    network: ws
    ws-opts:
      path: /ws
      headers:
        Host: hk.example.com
  - name: "日本 ss"
    type: ss
    server: jp.example.com
    port: 8388
    cipher: aes-256-gcm
    password: secret
proxy-groups:
  - name: 节点选择
    type: select
    proxies:
      - "香港 01"
      - "日本 ss"
"#;
        let parsed = parse_subscription(yaml);
        assert_eq!(parsed.format, SourceFormat::ClashYaml);
        assert_eq!(parsed.nodes.len(), 2);
        assert_eq!(parsed.groups.len(), 1);
        assert_eq!(parsed.groups[0].members.len(), 2);
        assert!(matches!(
            parsed.nodes[0].transport,
            Transport::WebSocket { .. }
        ));
    }

    #[test]
    fn parses_sip008() {
        let json = r#"{"version":1,"servers":[{"id":"1","remarks":"ss","server":"1.2.3.4","server_port":8388,"method":"chacha20-ietf-poly1305","password":"p"}]}"#;
        let parsed = parse_subscription(json);
        assert_eq!(parsed.format, SourceFormat::Sip008);
        assert_eq!(parsed.nodes.len(), 1);
    }

    #[test]
    fn parses_singbox_json() {
        let json = r#"{"outbounds":[{"type":"vless","tag":"v","server":"a.com","server_port":443,"uuid":"11111111-2222-3333-4444-555555555555","tls":{"enabled":true,"server_name":"a.com"}},{"type":"selector","tag":"s","outbounds":["v"]}]}"#;
        let parsed = parse_subscription(json);
        assert_eq!(parsed.format, SourceFormat::SingBoxJson);
        assert_eq!(parsed.nodes.len(), 1);
        assert_eq!(parsed.groups.len(), 1);
        assert_eq!(parsed.groups[0].name, "s");
        assert_eq!(parsed.groups[0].members, vec!["v"]);
    }

    #[test]
    fn singbox_json_subscription_parses_groups_routing_dns_and_comments() {
        let json = r#"
        // sing-box 1.12+ full subscription feed
        {
          "dns": {
            "servers": [
              {"type": "local", "tag": "local"},
              {"type": "https", "tag": "cf", "server": "1.1.1.1", "detour": "Proxy"},
              {"type": "udp", "tag": "cn", "server": "223.5.5.5", "detour": "direct"},
              {"type": "fakeip", "tag": "fakeip", "inet4_range": "198.18.0.0/15"},
              {"type": "hosts", "tag": "hosts", "predefined": {"app.example": ["192.0.2.10"]}}
            ],
            "rules": [
              {"rule_set": ["geosite-cn"], "action": "route", "server": "cn"}
            ],
            "final": "cf"
          },
          "outbounds": [
            {
              "type": "vless",
              "tag": "HK-01",
              "server": "hk.example.com",
              "server_port": 443,
              "uuid": "11111111-2222-3333-4444-555555555555",
              "network": "tcp",
              "tls": {
                "enabled": true,
                "server_name": "hk.example.com",
                "utls": {"enabled": true, "fingerprint": "chrome"},
                "reality": {"enabled": false, "public_key": "ignored"}
              },
              "transport": {
                "type": "ws",
                "path": "/ws",
                "headers": {"host": "cdn.example.com", "X-Custom": "v1"}
              }
            },
            {
              "type": "hysteria2",
              "tag": "US-01",
              "server": "us.example.com",
              "server_port": 443,
              "password": "secret",
              "tls": {"enabled": true, "server_name": "us.example.com"}
            },
            {
              "type": "urltest",
              "tag": "Auto",
              "outbounds": ["HK-01", "US-01"],
              "url": "https://www.gstatic.com/generate_204",
              "interval": "5m",
              "tolerance": 80
            },
            {
              "type": "selector",
              "tag": "Proxy",
              "outbounds": ["Auto", "HK-01", "US-01"],
              "default": "US-01"
            },
            {"type": "direct", "tag": "direct"}
          ],
          "route": {
            "rule_set": [
              {
                "type": "remote",
                "tag": "custom-ads",
                "format": "binary",
                "url": "https://example.com/ads.srs",
                "download_detour": "Proxy",
                "update_interval": "12h"
              }
            ],
            "rules": [
              {"action": "sniff"},
              {"action": "route-options"},
              {"ip_is_private": true, "outbound": "direct"},
              {"rule_set": ["custom-ads"], "action": "reject"},
              {"domain_suffix": ["work.example"], "outbound": "Auto"}
            ],
            "final": "Proxy"
          }
        }
        "#;
        let parsed = parse_subscription(json);
        assert_eq!(parsed.format, SourceFormat::SingBoxJson);
        assert_eq!(parsed.nodes.len(), 2);
        assert!(!parsed.nodes[0].udp);
        assert!(parsed.nodes[0].tls.reality.is_none());
        assert_eq!(parsed.nodes[0].tls.fingerprint.as_deref(), Some("chrome"));
        assert!(matches!(
            &parsed.nodes[0].transport,
            Transport::WebSocket { host: Some(h), headers, .. }
                if h == "cdn.example.com"
                    && headers.get("X-Custom").map(String::as_str) == Some("v1")
                    && !headers.keys().any(|k| k.eq_ignore_ascii_case("host"))
        ));

        assert_eq!(parsed.groups.len(), 2);
        let auto = parsed.groups.iter().find(|g| g.name == "Auto").unwrap();
        assert_eq!(auto.kind, GroupKind::UrlTest);
        assert_eq!(auto.members, vec!["HK-01", "US-01"]);
        assert_eq!(auto.interval_secs, Some(300));
        assert_eq!(auto.tolerance_ms, Some(80));
        assert_eq!(
            auto.url.as_deref(),
            Some("https://www.gstatic.com/generate_204")
        );

        let proxy = parsed.groups.iter().find(|g| g.name == "Proxy").unwrap();
        assert_eq!(proxy.kind, GroupKind::Selector);
        assert_eq!(proxy.default_member.as_deref(), Some("US-01"));
        assert_eq!(proxy.interval_secs, None);
        assert_eq!(proxy.tolerance_ms, None);
        assert_eq!(parsed.default_group.as_deref(), Some("Proxy"));

        assert!(parsed.has_routing());
        let routing = parsed.routing.as_ref().unwrap();
        assert_eq!(routing.rule_sets.len(), 1);
        assert_eq!(routing.rules.len(), 3);

        assert!(parsed.has_dns());
        let dns = parsed.dns.as_ref().unwrap();
        assert!(dns.fake_ip);
        assert_eq!(dns.final_server.as_deref(), Some("cf"));
        assert!(dns.hosts.contains_key("app.example"));
    }

    #[test]
    fn singbox_json_dns_only_and_unsupported_dns_rules_are_handled_safely() {
        // DNS-only sing-box JSON (with comment mentioning "proxies") still detects as SingBoxJson.
        let dns_only = r#"
        // comment mentioning "proxies" must not trigger Clash YAML fallback
        {
          "dns": {
            "servers": [
              {"type": "local", "tag": "local"},
              {"type": "https", "tag": "cf", "server": "1.1.1.1"}
            ],
            "final": "cf"
          }
        }
        "#;
        let parsed_dns_only = parse_subscription(dns_only);
        assert_eq!(parsed_dns_only.format, SourceFormat::SingBoxJson);
        assert!(parsed_dns_only.has_dns());
        assert!(parsed_dns_only.nodes.is_empty());

        // Inverted, logical, clash_mode, reject, and undefined/local rule_set DNS rules must be skipped.
        let feed = r#"
        {
          "dns": {
            "servers": [
              {"type": "local", "tag": "local"},
              {"type": "https", "tag": "remote", "server": "1.1.1.1"},
              {"type": "udp", "tag": "cn", "server": "223.5.5.5", "detour": "direct"}
            ],
            "rules": [
              {"rule_set": ["geosite-cn"], "invert": true, "action": "route", "server": "remote"},
              {"type": "logical", "mode": "and", "rules": [{"domain_suffix": ["bad.example"]}], "server": "remote"},
              {"clash_mode": "direct", "domain_suffix": ["mode.example"], "server": "cn"},
              {"domain_suffix": ["blocked.example"], "action": "reject", "server": "remote"},
              {"rule_set": ["local-secret"], "action": "route", "server": "cn"},
              {"rule_set": ["geosite-cn", "valid-remote"], "action": "route", "server": "cn"}
            ],
            "final": "remote"
          },
          "outbounds": [
            {"type": "vless", "tag": "N1", "server": "n1.example.com", "server_port": 443, "uuid": "11111111-2222-3333-4444-555555555555"}
          ],
          "route": {
            "rule_set": [
              {"type": "local", "tag": "local-secret", "format": "binary", "path": "/tmp/secret.srs"},
              {"type": "remote", "tag": "valid-remote", "format": "binary", "url": "https://example.com/valid.srs"}
            ]
          }
        }
        "#;
        let parsed = parse_subscription(feed);
        let dns = parsed.dns.expect("dns parsed");
        let remote = dns.servers.iter().find(|s| s.tag == "remote").unwrap();
        assert!(
            remote.domains.is_empty(),
            "inverted/logical/reject rules must not bind to remote"
        );
        let cn = dns.servers.iter().find(|s| s.tag == "cn").unwrap();
        assert_eq!(cn.domains, vec!["geosite:cn", "rule_set:valid-remote"]);
        assert!(parsed.warnings.iter().any(|w| w.contains("DNS 规则")));
    }

    #[test]
    fn garbage_is_reported() {
        let parsed = parse_subscription("not a subscription");
        assert!(parsed.nodes.is_empty());
        assert!(!parsed.warnings.is_empty());
    }

    #[test]
    fn phase1_clash_and_singbox_parse_extended_node_options() {
        let clash = r#"
proxies:
  - name: clash-hy2
    type: hysteria2
    server: hy2.example.com
    port: 443
    password: secret
    ports: 20000-30000,40000
    hop-interval: 25
    up: "50 Mbps"
    down: "200 Mbps"
    obfs: salamander
    obfs-password: obfs-secret
  - name: clash-ss-uot
    type: ss
    server: ss.example.com
    port: 8388
    cipher: aes-256-gcm
    password: pw
    udp-over-tcp: true
  - name: clash-xhttp
    type: vless
    server: xhttp.example.com
    port: 443
    uuid: 11111111-2222-3333-4444-555555555555
    encryption: mlkem768x25519plus.native.example
    tls: true
    network: xhttp
    reality-opts:
      public-key: pbk-demo
      short-id: abcd
      spider-x: /spider
      pqv: pqv-demo
    xhttp-opts:
      path: /split
      host: cdn.example.com
      mode: packet-up
"#;
        let parsed = parse_subscription(clash);
        assert_eq!(parsed.format, SourceFormat::ClashYaml);
        assert_eq!(parsed.nodes.len(), 3);
        let hy2 = &parsed.nodes[0];
        assert_eq!(hy2.credentials.server_ports, vec!["20000:30000", "40000"]);
        assert_eq!(hy2.credentials.hop_interval_secs, Some(25));
        assert_eq!(hy2.credentials.up_mbps, Some(50));
        assert_eq!(hy2.credentials.down_mbps, Some(200));

        let ss = &parsed.nodes[1];
        assert!(ss.udp_over_tcp);

        let vless = &parsed.nodes[2];
        assert_eq!(
            vless.credentials.vless_encryption.as_deref(),
            Some("mlkem768x25519plus.native.example")
        );
        let reality = vless.tls.reality.as_ref().unwrap();
        assert_eq!(reality.spider_x.as_deref(), Some("/spider"));
        assert_eq!(reality.mldsa65_verify.as_deref(), Some("pqv-demo"));
        assert!(matches!(
            &vless.transport,
            Transport::Xhttp { path, host: Some(h), mode, .. }
                if path == "/split" && h == "cdn.example.com" && *mode == crate::model::XhttpMode::PacketUp
        ));

        let sb = r#"{
            "outbounds": [
                {
                    "type": "hysteria2",
                    "tag": "sb-hy2",
                    "server": "hy2.example.com",
                    "server_port": 443,
                    "password": "pw",
                    "server_ports": ["20000:30000", "40000:40000"],
                    "hop_interval": "30s",
                    "up_mbps": 100,
                    "down_mbps": 300,
                    "tls": {"enabled": true}
                },
                {
                    "type": "shadowsocks",
                    "tag": "sb-ss",
                    "server": "ss.example.com",
                    "server_port": 8388,
                    "method": "aes-256-gcm",
                    "password": "pw",
                    "udp_over_tcp": {"enabled": true, "version": 2}
                }
            ]
        }"#;
        let sb_parsed = parse_subscription(sb);
        assert_eq!(sb_parsed.nodes.len(), 2);
        assert_eq!(
            sb_parsed.nodes[0].credentials.server_ports,
            vec!["20000:30000", "40000"]
        );
        assert_eq!(sb_parsed.nodes[0].credentials.hop_interval_secs, Some(30));
        assert_eq!(sb_parsed.nodes[0].credentials.up_mbps, Some(100));
        assert_eq!(sb_parsed.nodes[0].credentials.down_mbps, Some(300));
        assert!(sb_parsed.nodes[1].udp_over_tcp);
    }

    #[test]
    fn phase2_parses_clash_and_singbox_new_protocols_and_features() {
        let clash = r#"
proxies:
  - name: clash-hy1
    type: hysteria
    server: hy1.example.com
    port: 443
    auth_str: auth-1
    obfs: xplus-key
    up: "20 Mbps"
    down: "100 Mbps"
    sni: hy1.example.com
    skip-cert-verify: true
  - name: clash-snell
    type: snell
    server: snell.example.com
    port: 6160
    psk: snell-psk
    version: 4
    obfs-opts:
      mode: http
      host: bing.com
  - name: clash-ssh
    type: ssh
    server: ssh.example.com
    port: 22
    username: ops
    password: secret
  - name: clash-ss-stls
    type: ss
    server: stls.example.com
    port: 443
    cipher: aes-128-gcm
    password: inner-ss-password
    plugin: shadow-tls
    plugin-opts:
      host: stls.example.com
      password: outer-stls-password
      version: 3
  - name: clash-ws-mux
    type: vless
    server: ws.example.com
    port: 443
    uuid: 11111111-2222-3333-4444-555555555555
    tls: true
    client-fingerprint: chrome
    ech-opts:
      enable: true
      config: ECH-CLASH
    network: ws
    ws-opts:
      path: /chat
      max-early-data: 2048
      early-data-header-name: Sec-WebSocket-Protocol
    smux:
      enabled: true
      protocol: h2mux
      max-connections: 4
      padding: true
"#;
        let clash_parsed = parse_subscription(clash);
        assert_eq!(clash_parsed.nodes.len(), 5);
        assert_eq!(clash_parsed.nodes[0].protocol, Protocol::Hysteria);
        assert_eq!(
            clash_parsed.nodes[0].credentials.password.as_deref(),
            Some("auth-1")
        );
        assert_eq!(clash_parsed.nodes[1].protocol, Protocol::Snell);
        assert_eq!(clash_parsed.nodes[2].protocol, Protocol::Ssh);
        assert_eq!(clash_parsed.nodes[2].port, 22);
        assert_eq!(clash_parsed.nodes[3].protocol, Protocol::Shadowtls);
        assert_eq!(
            clash_parsed.nodes[3].credentials.password.as_deref(),
            Some("outer-stls-password")
        );
        assert_eq!(
            clash_parsed.nodes[3]
                .credentials
                .shadowtls
                .as_ref()
                .and_then(|s| s.inner_password.as_deref()),
            Some("inner-ss-password")
        );
        let ws_mux = &clash_parsed.nodes[4];
        assert_eq!(ws_mux.tls.fingerprint.as_deref(), Some("chrome"));
        assert_eq!(ws_mux.tls.ech_config.as_deref(), Some("ECH-CLASH"));
        assert!(ws_mux.multiplex.enabled && ws_mux.multiplex.max_connections == Some(4));
        assert!(matches!(
            &ws_mux.transport,
            Transport::WebSocket {
                max_early_data: Some(2048),
                ..
            }
        ));

        let sb = r#"{
            "outbounds": [
                {
                    "type": "naive",
                    "tag": "sb-naive",
                    "server": "naive.example.com",
                    "server_port": 443,
                    "username": "alice",
                    "password": "pw",
                    "quic": true,
                    "tls": {
                        "enabled": true,
                        "ech": {"enabled": true, "config": ["ECH-SB"]},
                        "certificate": "-----BEGIN CERTIFICATE-----\nDEMO\n-----END CERTIFICATE-----",
                        "certificate_public_key_sha256": ["deadbeef"],
                        "fragment": true
                    }
                },
                {
                    "type": "masque-client",
                    "tag": "sb-masque",
                    "server": "masque.example.com",
                    "server_port": 443,
                    "path": "/.well-known/masque/udp/",
                    "version": 2
                }
            ]
        }"#;
        let sb_parsed = parse_subscription(sb);
        assert_eq!(sb_parsed.nodes.len(), 2);
        assert_eq!(sb_parsed.nodes[0].protocol, Protocol::Naive);
        assert_eq!(sb_parsed.nodes[0].tls.ech_config.as_deref(), Some("ECH-SB"));
        assert!(sb_parsed.nodes[0].tls.ca_pem.is_some());
        assert_eq!(sb_parsed.nodes[0].tls.cert_sha256, vec!["deadbeef"]);
        assert!(sb_parsed.nodes[0].fragment.enabled);
        assert_eq!(sb_parsed.nodes[1].protocol, Protocol::Masque);
        assert_eq!(
            sb_parsed.nodes[1]
                .credentials
                .masque
                .as_ref()
                .and_then(|m| m.version),
            Some(2)
        );
    }
}
