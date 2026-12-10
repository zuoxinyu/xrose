//! Node -> share link, for clipboard export and QR codes.

use crate::model::{Node, Protocol, Transport};
use crate::util::encode_base64;

use super::links::{format_host, percent_encode};

pub fn node_to_share_link(node: &Node) -> Option<String> {
    match node.protocol {
        Protocol::Vmess => export_vmess(node),
        Protocol::Vless => export_standard(node, "vless"),
        Protocol::Trojan => export_standard(node, "trojan"),
        Protocol::Anytls => export_standard(node, "anytls"),
        Protocol::Shadowsocks => export_ss(node),
        Protocol::Hysteria => export_hysteria_v1(node),
        Protocol::Hysteria2 => export_hysteria2(node),
        Protocol::Tuic => export_tuic(node),
        Protocol::Naive => export_naive(node),
        Protocol::Socks => export_plain(node, "socks"),
        Protocol::Http => export_plain(node, "http"),
        Protocol::Wireguard => export_wireguard(node),
        Protocol::Shadowtls
        | Protocol::Ssh
        | Protocol::Snell
        | Protocol::Masque
        | Protocol::Chain => None,
        Protocol::Openvpn | Protocol::Openconnect => {
            let mut portable = node.clone();
            portable.id.clear();
            portable.subscription_id = None;
            portable.sort = 0;
            Some(format!(
                "xrose://vpn/{}",
                encode_base64(&serde_json::to_vec(&portable).ok()?)
            ))
        }
    }
}

fn export_wireguard(node: &Node) -> Option<String> {
    let wg = node.credentials.wireguard.as_ref()?;
    wg.validate().ok()?;
    let params = vec![
        ("publickey".into(), wg.public_key.clone()),
        ("presharedkey".into(), wg.pre_shared_key.clone()),
        ("address".into(), wg.addresses.join(",")),
        ("allowedips".into(), wg.allowed_ips.join(",")),
        ("mtu".into(), wg.mtu.to_string()),
        (
            "reserved".into(),
            wg.reserved
                .iter()
                .map(u8::to_string)
                .collect::<Vec<_>>()
                .join(","),
        ),
    ];
    Some(format!(
        "wireguard://{}@{}:{}?{}#{}",
        percent_encode(&wg.private_key),
        format_host(&node.server),
        node.port,
        encode_query(&params),
        percent_encode(&node.name)
    ))
}

fn export_vmess(node: &Node) -> Option<String> {
    let uuid = node.credentials.uuid.clone()?;
    let mut ws_path_buf = None;
    let (net, kind, host, path) = match &node.transport {
        Transport::Tcp => ("tcp", "", "", ""),
        Transport::WebSocket {
            path,
            host,
            max_early_data,
            ..
        } => {
            let path_str = if let Some(ed) = max_early_data.filter(|v| *v > 0)
                && !path.contains("ed=")
            {
                let sep = if path.contains('?') { '&' } else { '?' };
                ws_path_buf.insert(format!("{path}{sep}ed={ed}")).as_str()
            } else {
                path.as_str()
            };
            ("ws", "", host.as_deref().unwrap_or(""), path_str)
        }
        Transport::Grpc { service_name } => ("grpc", "", "", service_name.as_str()),
        Transport::Http2 { path, host } => ("h2", "", host.as_deref().unwrap_or(""), path.as_str()),
        Transport::HttpUpgrade { path, host } => (
            "httpupgrade",
            "",
            host.as_deref().unwrap_or(""),
            path.as_str(),
        ),
        Transport::Xhttp {
            path, host, mode, ..
        } => (
            "xhttp",
            mode.as_str(),
            host.as_deref().unwrap_or(""),
            path.as_str(),
        ),
        Transport::Quic => ("quic", "", "", ""),
        Transport::Kcp {
            seed,
            header_type,
            header_domain,
            ..
        } => (
            "kcp",
            header_type.as_deref().unwrap_or("none"),
            header_domain.as_deref().unwrap_or(""),
            seed.as_deref().unwrap_or(""),
        ),
    };
    let value = serde_json::json!({
        "v": "2",
        "ps": node.name,
        "add": node.server,
        "port": node.port.to_string(),
        "id": uuid,
        "aid": node.credentials.alter_id.to_string(),
        "scy": node.credentials.method.as_deref().unwrap_or("auto"),
        "net": net,
        "type": kind,
        "host": host,
        "path": path,
        "tls": if node.tls.enabled || node.tls.reality.is_some() { "tls" } else { "" },
        "sni": node.tls.server_name.clone().unwrap_or_default(),
        "insecure": if node.tls.insecure { "1" } else { "0" },
        "alpn": node.tls.alpn.join(","),
        "fp": node.tls.fingerprint.clone().unwrap_or_default()
    });
    Some(format!(
        "vmess://{}",
        encode_base64(value.to_string().as_bytes())
    ))
}

fn export_standard(node: &Node, scheme: &str) -> Option<String> {
    let user = if scheme == "vless" {
        percent_encode(node.credentials.uuid.as_deref()?)
    } else {
        percent_encode(node.credentials.password.as_deref()?)
    };
    let mut params: Vec<(String, String)> = Vec::new();
    if scheme == "vless" {
        params.push((
            "encryption".into(),
            node.credentials
                .vless_encryption
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("none")
                .to_string(),
        ));
    }
    let security = if node.tls.reality.is_some() {
        "reality"
    } else if node.tls.enabled {
        "tls"
    } else {
        "none"
    };
    params.push(("security".into(), security.into()));
    if scheme == "anytls" {
        if let Some(options) = &node.credentials.anytls {
            if let Some(value) = &options.idle_session_check_interval {
                params.push(("idle_session_check_interval".into(), value.clone()));
            }
            if let Some(value) = &options.idle_session_timeout {
                params.push(("idle_session_timeout".into(), value.clone()));
            }
            if let Some(value) = options.min_idle_session {
                params.push(("min_idle_session".into(), value.to_string()));
            }
        }
    }
    push_tls_params(node, &mut params);
    push_transport_params(node, &mut params);
    if let Some(flow) = &node.credentials.flow {
        if !flow.is_empty() {
            params.push(("flow".into(), flow.clone()));
        }
    }
    Some(format!(
        "{scheme}://{user}@{}:{}?{}#{}",
        format_host(&node.server),
        node.port,
        encode_query(&params),
        percent_encode(&node.name)
    ))
}

fn export_ss(node: &Node) -> Option<String> {
    let method = node.credentials.method.clone()?;
    let password = node.credentials.password.clone()?;
    let credentials = encode_base64(format!("{method}:{password}").as_bytes());
    let mut query = Vec::new();
    if let Some(plugin) = &node.credentials.plugin {
        let mut plugin_value = plugin.clone();
        if let Some(opts) = &node.credentials.plugin_opts {
            if !opts.is_empty() {
                plugin_value.push(';');
                plugin_value.push_str(opts);
            }
        }
        query.push(("plugin".into(), plugin_value));
    }
    let suffix = if query.is_empty() {
        String::new()
    } else {
        format!("?{}", encode_query(&query))
    };
    Some(format!(
        "ss://{credentials}@{}:{}{suffix}#{}",
        format_host(&node.server),
        node.port,
        percent_encode(&node.name)
    ))
}

fn export_hysteria2(node: &Node) -> Option<String> {
    let password = node.credentials.password.clone()?;
    let mut params = Vec::new();
    if let Some(sni) = &node.tls.server_name {
        params.push(("sni".into(), sni.clone()));
    }
    if node.tls.insecure {
        params.push(("insecure".into(), "1".into()));
    }
    if let Some(obfs) = &node.credentials.obfs {
        params.push(("obfs".into(), obfs.clone()));
        if let Some(p) = &node.credentials.obfs_password {
            params.push(("obfs-password".into(), p.clone()));
        }
    }
    if !node.credentials.server_ports.is_empty() {
        let mport = node
            .credentials
            .server_ports
            .iter()
            .filter_map(|p| crate::model::Credentials::normalize_port_hop(p))
            .map(|p| p.replace(':', "-"))
            .collect::<Vec<_>>()
            .join(",");
        if !mport.is_empty() {
            params.push(("mport".into(), mport));
        }
    }
    if let Some(hop) = node.credentials.hop_interval_secs.filter(|v| *v > 0) {
        params.push(("mportHopInt".into(), hop.to_string()));
    }
    if let Some(up) = node.credentials.up_mbps.filter(|v| *v > 0) {
        params.push(("upmbps".into(), up.to_string()));
    }
    if let Some(down) = node.credentials.down_mbps.filter(|v| *v > 0) {
        params.push(("downmbps".into(), down.to_string()));
    }
    Some(format!(
        "hysteria2://{}@{}:{}?{}#{}",
        percent_encode(&password),
        format_host(&node.server),
        node.port,
        encode_query(&params),
        percent_encode(&node.name)
    ))
}

fn export_tuic(node: &Node) -> Option<String> {
    let uuid = node.credentials.uuid.clone()?;
    let password = node.credentials.password.clone().unwrap_or_default();
    let mut params = Vec::new();
    if let Some(sni) = &node.tls.server_name {
        params.push(("sni".into(), sni.clone()));
    }
    if node.tls.insecure {
        params.push(("allow_insecure".into(), "1".into()));
    }
    if let Some(cc) = &node.credentials.congestion_control {
        params.push(("congestion_control".into(), cc.clone()));
    }
    if let Some(mode) = &node.credentials.udp_relay_mode {
        params.push(("udp_relay_mode".into(), mode.clone()));
    }
    Some(format!(
        "tuic://{}:{}@{}:{}?{}#{}",
        percent_encode(&uuid),
        percent_encode(&password),
        format_host(&node.server),
        node.port,
        encode_query(&params),
        percent_encode(&node.name)
    ))
}

fn export_plain(node: &Node, scheme: &str) -> Option<String> {
    let mut result = format!("{scheme}://");
    if node.credentials.username.is_some() || node.credentials.password.is_some() {
        let user = node.credentials.username.clone().unwrap_or_default();
        let pass = node.credentials.password.clone().unwrap_or_default();
        result.push_str(&percent_encode(&format!("{user}:{pass}")));
        result.push('@');
    }
    result.push_str(&format_host(&node.server));
    result.push_str(&format!(":{}", node.port));
    if node.protocol == Protocol::Http {
        result.push_str("?xrose=proxy");
    }
    result.push_str(&format!("#{}", percent_encode(&node.name)));
    Some(result)
}

fn export_hysteria_v1(node: &Node) -> Option<String> {
    let mut params = Vec::new();
    params.push(("protocol".into(), "udp".into()));
    if let Some(auth) = node
        .credentials
        .password
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        params.push(("auth".into(), auth.to_string()));
    }
    if let Some(sni) = &node.tls.server_name {
        params.push(("peer".into(), sni.clone()));
    }
    if node.tls.insecure {
        params.push(("insecure".into(), "1".into()));
    }
    if !node.tls.alpn.is_empty() {
        params.push(("alpn".into(), node.tls.alpn.join(",")));
    }
    if let Some(obfs) = node.credentials.obfs.as_deref().filter(|s| !s.is_empty()) {
        params.push(("obfs".into(), obfs.to_string()));
    }
    if let Some(obfs_pw) = node
        .credentials
        .obfs_password
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        params.push(("obfsParam".into(), obfs_pw.to_string()));
    }
    if !node.credentials.server_ports.is_empty() {
        let mport = node
            .credentials
            .server_ports
            .iter()
            .filter_map(|p| crate::model::Credentials::normalize_port_hop(p))
            .map(|p| p.replace(':', "-"))
            .collect::<Vec<_>>()
            .join(",");
        if !mport.is_empty() {
            params.push(("mport".into(), mport));
        }
    }
    if let Some(hop) = node.credentials.hop_interval_secs.filter(|v| *v > 0) {
        params.push(("hop-interval".into(), hop.to_string()));
    }
    if let Some(up) = node.credentials.up_mbps.filter(|v| *v > 0) {
        params.push(("upmbps".into(), up.to_string()));
    }
    if let Some(down) = node.credentials.down_mbps.filter(|v| *v > 0) {
        params.push(("downmbps".into(), down.to_string()));
    }
    Some(format!(
        "hysteria://{}:{}?{}#{}",
        format_host(&node.server),
        node.port,
        encode_query(&params),
        percent_encode(&node.name)
    ))
}

fn export_naive(node: &Node) -> Option<String> {
    let user = node.credentials.username.as_deref()?;
    let pass = node.credentials.password.as_deref()?;
    let naive = node.credentials.naive.as_ref();
    let scheme = if naive.is_some_and(|n| n.quic) {
        "naive+quic"
    } else {
        "naive+https"
    };
    let mut params = Vec::new();
    if let Some(sni) = &node.tls.server_name {
        params.push(("sni".into(), sni.clone()));
    }
    if node.tls.insecure {
        params.push(("allowInsecure".into(), "1".into()));
    }
    if !node.tls.alpn.is_empty() {
        params.push(("alpn".into(), node.tls.alpn.join(",")));
    }
    if let Some(n) = naive {
        if let Some(conc) = n.insecure_concurrency.filter(|v| *v > 0) {
            params.push(("insecure-concurrency".into(), conc.to_string()));
        }
        if let Some(cc) = n
            .quic_congestion_control
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            params.push(("quic-congestion-control".into(), cc.to_string()));
        }
        if !n.extra_headers.is_empty() {
            let raw = n
                .extra_headers
                .iter()
                .map(|(k, v)| format!("{k}:{v}"))
                .collect::<Vec<_>>()
                .join("\n");
            params.push(("extra-headers".into(), raw));
        }
    }
    if node.udp_over_tcp {
        params.push(("udp-over-tcp".into(), "1".into()));
    }
    let query = if params.is_empty() {
        String::new()
    } else {
        format!("?{}", encode_query(&params))
    };
    Some(format!(
        "{scheme}://{}:{}@{}:{}{query}#{}",
        percent_encode(user),
        percent_encode(pass),
        format_host(&node.server),
        node.port,
        percent_encode(&node.name)
    ))
}

fn push_tls_params(node: &Node, params: &mut Vec<(String, String)>) {
    if let Some(sni) = &node.tls.server_name {
        params.push(("sni".into(), sni.clone()));
    }
    if node.tls.insecure {
        params.push(("allowInsecure".into(), "1".into()));
    }
    if !node.tls.alpn.is_empty() {
        params.push(("alpn".into(), node.tls.alpn.join(",")));
    }
    if let Some(fp) = &node.tls.fingerprint {
        params.push(("fp".into(), fp.clone()));
    }
    if let Some(reality) = &node.tls.reality {
        params.push(("pbk".into(), reality.public_key.clone()));
        if !reality.short_id.is_empty() {
            params.push(("sid".into(), reality.short_id.clone()));
        }
        if let Some(spx) = reality.spider_x.as_deref().filter(|s| !s.is_empty()) {
            params.push(("spx".into(), spx.to_string()));
        }
        if let Some(pqv) = reality.mldsa65_verify.as_deref().filter(|s| !s.is_empty()) {
            params.push(("pqv".into(), pqv.to_string()));
        }
    }
}

fn push_transport_params(node: &Node, params: &mut Vec<(String, String)>) {
    match &node.transport {
        Transport::Tcp => params.push(("type".into(), "tcp".into())),
        Transport::WebSocket {
            path,
            host,
            max_early_data,
            ..
        } => {
            params.push(("type".into(), "ws".into()));
            let mut full_path = path.clone();
            if let Some(ed) = max_early_data.filter(|v| *v > 0)
                && !full_path.contains("ed=")
            {
                let sep = if full_path.contains('?') { '&' } else { '?' };
                full_path.push_str(&format!("{sep}ed={ed}"));
            }
            params.push(("path".into(), full_path));
            if let Some(host) = host {
                params.push(("host".into(), host.clone()));
            }
        }
        Transport::Grpc { service_name } => {
            params.push(("type".into(), "grpc".into()));
            params.push(("serviceName".into(), service_name.clone()));
        }
        Transport::Http2 { path, host } => {
            params.push(("type".into(), "h2".into()));
            params.push(("path".into(), path.clone()));
            if let Some(host) = host {
                params.push(("host".into(), host.clone()));
            }
        }
        Transport::HttpUpgrade { path, host } => {
            params.push(("type".into(), "httpupgrade".into()));
            params.push(("path".into(), path.clone()));
            if let Some(host) = host {
                params.push(("host".into(), host.clone()));
            }
        }
        Transport::Xhttp {
            path,
            host,
            mode,
            extra,
            ..
        } => {
            params.push(("type".into(), "xhttp".into()));
            params.push(("path".into(), path.clone()));
            if let Some(host) = host.as_deref().filter(|h| !h.is_empty()) {
                params.push(("host".into(), host.to_string()));
            }
            if *mode != crate::model::XhttpMode::Auto {
                params.push(("mode".into(), mode.as_str().into()));
            }
            if let Some(extra) = extra.as_ref().filter(|v| !v.is_null()) {
                params.push(("extra".into(), extra.to_string()));
            }
        }
        Transport::Quic => params.push(("type".into(), "quic".into())),
        Transport::Kcp {
            seed,
            header_type,
            header_domain,
            ..
        } => {
            params.push(("type".into(), "kcp".into()));
            if let Some(ht) = header_type.as_deref().filter(|s| !s.is_empty()) {
                params.push(("headerType".into(), ht.to_string()));
            }
            if let Some(hd) = header_domain.as_deref().filter(|s| !s.is_empty()) {
                params.push(("host".into(), hd.to_string()));
            }
            if let Some(seed) = seed.as_deref().filter(|s| !s.is_empty()) {
                params.push(("seed".into(), seed.to_string()));
            }
        }
    }
}

fn encode_query(params: &[(String, String)]) -> String {
    params
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

#[cfg(test)]
mod tests {
    #[test]
    fn wireguard_share_roundtrip_preserves_all_options() {
        let mut wg = Node::new("fixture wg", Protocol::Wireguard, "2001:db8::1", 51820);
        wg.credentials.wireguard = Some(crate::model::WireguardOptions {
            private_key: crate::util::encode_base64(&[1; 32]),
            public_key: crate::util::encode_base64(&[2; 32]),
            pre_shared_key: crate::util::encode_base64(&[3; 32]),
            addresses: vec!["10.0.0.2/32".into(), "fd00::2/128".into()],
            reserved: [1, 2, 3],
            ..Default::default()
        });
        let link = node_to_share_link(&wg).unwrap();
        assert!(super::super::links::is_share_link(&link));
        let restored = super::super::links::parse_share_link(&link).unwrap();
        assert_eq!(restored.credentials, wg.credentials);
        assert_eq!(restored.server, wg.server);
        assert_eq!(restored.name, wg.name);
        let draft = crate::model::NodeDraft::from(&restored);
        assert_eq!(
            draft
                .apply_to(&restored, crate::model::CoreKind::Xray)
                .unwrap()
                .credentials,
            restored.credentials
        );
    }

    #[test]
    fn anytls_session_options_survive_share_and_edit() {
        let mut node = Node::new("anytls", Protocol::Anytls, "example.com", 443);
        node.tls.enabled = true;
        node.credentials.password = Some("fake-password:/@".into());
        node.credentials.anytls = Some(crate::model::AnytlsOptions {
            idle_session_check_interval: Some("30s".into()),
            idle_session_timeout: Some("60s".into()),
            min_idle_session: Some(4),
        });
        let restored =
            super::super::links::parse_share_link(&node_to_share_link(&node).unwrap()).unwrap();
        assert_eq!(restored.credentials, node.credentials);
        let edited = crate::model::NodeDraft::from(&node)
            .apply_to(&node, crate::model::CoreKind::SingBox)
            .unwrap();
        assert_eq!(edited.credentials, node.credentials);
    }

    #[test]
    fn anytls_roundtrip_preserves_escaped_password_and_tls() {
        let mut node = Node::new("AnyTLS 测试", Protocol::Anytls, "2001:db8::1", 8443);
        node.credentials.password = Some("fake:p@ss/%?密碼".into());
        node.tls.enabled = true;
        node.tls.server_name = Some("tls.example.com".into());
        node.tls.insecure = true;
        node.tls.alpn = vec!["h2".into(), "http/1.1".into()];
        let parsed = roundtrip(node.clone());
        assert_eq!(parsed.protocol, Protocol::Anytls);
        assert_eq!(parsed.server, node.server);
        assert_eq!(parsed.port, node.port);
        assert_eq!(parsed.name, node.name);
        assert_eq!(parsed.credentials.password, node.credentials.password);
        assert_eq!(parsed.tls, node.tls);
        let default_tls =
            super::super::links::parse_share_link("anytls://fake@example.com#default").unwrap();
        assert!(default_tls.tls.enabled);
        assert_eq!(default_tls.port, 443);
        assert!(super::super::links::is_share_link(
            "anytls://fake@example.com"
        ));
    }

    use super::*;
    use crate::model::Node;

    fn roundtrip(node: Node) -> Node {
        let link = node_to_share_link(&node).expect("link");
        super::super::links::parse_share_link(&link).expect("parsed")
    }

    #[test]
    fn vless_roundtrip() {
        let mut node = Node::new("test node", Protocol::Vless, "example.com", 443);
        node.credentials.uuid = Some("11111111-2222-3333-4444-555555555555".into());
        node.tls.enabled = true;
        node.tls.server_name = Some("cdn.example.com".into());
        node.transport = Transport::WebSocket {
            path: "/ws".into(),
            host: Some("cdn.example.com".into()),
            headers: Default::default(),
            max_early_data: None,
            early_data_header_name: None,
        };
        let parsed = roundtrip(node);
        assert_eq!(parsed.name, "test node");
        assert_eq!(parsed.tls.server_name.as_deref(), Some("cdn.example.com"));
    }

    #[test]
    fn ss_roundtrip() {
        let mut node = Node::new("ss", Protocol::Shadowsocks, "1.2.3.4", 8388);
        node.credentials.method = Some("aes-256-gcm".into());
        node.credentials.password = Some("secret".into());
        let parsed = roundtrip(node);
        assert_eq!(parsed.credentials.password.as_deref(), Some("secret"));
    }

    #[test]
    fn phase1_share_link_roundtrips_xhttp_vless_encryption_kcp_and_hy2() {
        let mut vless = Node::new("XHTTP-VLESS", Protocol::Vless, "xhttp.example.com", 443);
        vless.credentials.uuid = Some("11111111-2222-3333-4444-555555555555".into());
        vless.credentials.vless_encryption = Some("mlkem768x25519plus.native.0rtt.test".into());
        vless.tls.enabled = true;
        vless.tls.server_name = Some("cdn.example.com".into());
        vless.tls.reality = Some(crate::model::RealityOptions {
            public_key: "pbk-test".into(),
            short_id: "01ab".into(),
            spider_x: Some("/crawl".into()),
            mldsa65_verify: Some("pqv-test".into()),
        });
        vless.transport = Transport::Xhttp {
            path: "/split".into(),
            host: Some("edge.example.com".into()),
            mode: crate::model::XhttpMode::PacketUp,
            headers: Default::default(),
            extra: Some(serde_json::json!({"noGRPCHeader": true})),
        };
        let vless_restored = roundtrip(vless.clone());
        assert_eq!(
            vless_restored.credentials.vless_encryption,
            vless.credentials.vless_encryption
        );
        assert_eq!(vless_restored.tls.reality, vless.tls.reality);
        assert!(matches!(
            vless_restored.transport,
            Transport::Xhttp {
                path,
                host: Some(h),
                mode: crate::model::XhttpMode::PacketUp,
                extra: Some(ext),
                ..
            } if path == "/split" && h == "edge.example.com" && ext["noGRPCHeader"] == true
        ));

        let mut kcp = Node::new("KCP-VLESS", Protocol::Vless, "kcp.example.com", 20000);
        kcp.credentials.uuid = Some("22222222-2222-3333-4444-555555555555".into());
        kcp.transport = Transport::Kcp {
            seed: Some("seed-value".into()),
            header_type: Some("dtls".into()),
            header_domain: Some("kcp.example.com".into()),
            mtu: None,
            tti: None,
            uplink_capacity: None,
            downlink_capacity: None,
            congestion: None,
        };
        let kcp_restored = roundtrip(kcp);
        assert!(matches!(
            kcp_restored.transport,
            Transport::Kcp {
                seed: Some(s),
                header_type: Some(ht),
                header_domain: Some(hd),
                ..
            } if s == "seed-value" && ht == "dtls" && hd == "kcp.example.com"
        ));

        let mut hy2 = Node::new("Hy2-Hop", Protocol::Hysteria2, "hy2.example.com", 443);
        hy2.credentials.password = Some("pw".into());
        hy2.credentials.server_ports = vec!["20000:30000".into(), "40000".into()];
        hy2.credentials.hop_interval_secs = Some(25);
        hy2.credentials.up_mbps = Some(50);
        hy2.credentials.down_mbps = Some(200);
        hy2.tls.enabled = true;
        let hy2_restored = roundtrip(hy2);
        assert_eq!(
            hy2_restored.credentials.server_ports,
            vec!["20000:30000", "40000"]
        );
        assert_eq!(hy2_restored.credentials.hop_interval_secs, Some(25));
        assert_eq!(hy2_restored.credentials.up_mbps, Some(50));
        assert_eq!(hy2_restored.credentials.down_mbps, Some(200));

        let mut ws_ed = Node::new("WS-ED", Protocol::Vless, "ws.example.com", 443);
        ws_ed.credentials.uuid = Some("33333333-2222-3333-4444-555555555555".into());
        ws_ed.tls.enabled = true;
        ws_ed.transport = Transport::WebSocket {
            path: "/chat".into(),
            host: Some("cdn.example.com".into()),
            headers: Default::default(),
            max_early_data: Some(2048),
            early_data_header_name: Some("Sec-WebSocket-Protocol".into()),
        };
        let ws_ed_link = node_to_share_link(&ws_ed).unwrap();
        assert!(ws_ed_link.contains("ed%3D2048") || ws_ed_link.contains("ed=2048"));
        let ws_ed_restored = roundtrip(ws_ed);
        assert!(matches!(
            ws_ed_restored.transport,
            Transport::WebSocket {
                ref path,
                max_early_data: Some(2048),
                ..
            } if path == "/chat"
        ));

        let mut hy1 = Node::new("Hy1", Protocol::Hysteria, "hy1.example.com", 443);
        hy1.credentials.password = Some("auth-token".into());
        hy1.credentials.obfs = Some("xplus".into());
        hy1.credentials.obfs_password = Some("obfs-key".into());
        hy1.credentials.up_mbps = Some(30);
        hy1.credentials.down_mbps = Some(150);
        hy1.tls.enabled = true;
        hy1.tls.server_name = Some("hy1.example.com".into());
        let hy1_restored = roundtrip(hy1);
        assert_eq!(
            hy1_restored.credentials.password.as_deref(),
            Some("auth-token")
        );
        assert_eq!(
            hy1_restored.credentials.obfs_password.as_deref(),
            Some("obfs-key")
        );

        let mut naive = Node::new("NaiveNode", Protocol::Naive, "naive.example.com", 443);
        naive.credentials.username = Some("bob".into());
        naive.credentials.password = Some("pw123".into());
        naive.credentials.naive = Some(crate::model::NaiveOptions {
            quic: true,
            ..Default::default()
        });
        naive.tls.enabled = true;
        let naive_restored = roundtrip(naive);
        assert_eq!(naive_restored.credentials.username.as_deref(), Some("bob"));
        assert!(
            naive_restored
                .credentials
                .naive
                .as_ref()
                .is_some_and(|n| n.quic)
        );

        for non_export in [
            Protocol::Shadowtls,
            Protocol::Ssh,
            Protocol::Snell,
            Protocol::Masque,
        ] {
            let n = Node::new("NonExport", non_export, "example.com", 443);
            assert!(node_to_share_link(&n).is_none());
        }
    }
}
