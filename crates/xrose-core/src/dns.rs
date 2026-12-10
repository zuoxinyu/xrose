//! DNS presets and validation. DNS is the most error-prone part of a proxy
//! config, so both compile-time validation and one-click templates live here.

pub mod probe;

use serde::{Deserialize, Serialize};

use crate::model::{DnsConfig, DnsServer, DnsServerType};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DnsPreset {
    /// fake-ip + split China/overseas. Best for sing-box.
    #[default]
    SplitFakeIp,
    /// Split DNS without fake-ip (works on Xray too).
    Split,
    /// Encrypted only; no split. Bypasses ISP DNS but may leak less metadata.
    Encrypted,
    /// System resolver only.
    System,
}

impl DnsPreset {
    pub fn label(&self) -> &'static str {
        match self {
            DnsPreset::SplitFakeIp => "分流 + fake-ip（推荐 sing-box）",
            DnsPreset::Split => "分流 DNS（兼容 Xray）",
            DnsPreset::Encrypted => "全加密 DNS（DoH/DoT）",
            DnsPreset::System => "系统 DNS",
        }
    }

    pub fn all() -> [DnsPreset; 4] {
        [
            DnsPreset::SplitFakeIp,
            DnsPreset::Split,
            DnsPreset::Encrypted,
            DnsPreset::System,
        ]
    }
}

fn preset_spec(preset: DnsPreset) -> (bool, Vec<DnsServer>, Option<String>) {
    match preset {
        DnsPreset::SplitFakeIp => (
            true,
            crate::model::dns::default_servers(),
            Some("local".into()),
        ),
        DnsPreset::Split => (
            false,
            crate::model::dns::default_servers()
                .into_iter()
                .filter(|s| !s.is_fakeip())
                .collect(),
            Some("remote".into()),
        ),
        DnsPreset::Encrypted => {
            let mut remote = DnsServer::https("remote", "1.1.1.1").with_id("dns-preset-remote");
            remote.detour = Some("proxy".into());
            remote.preset_managed = Some(true);
            let mut backup = DnsServer::https("backup", "dns.google").with_id("dns-preset-backup");
            backup.preset_managed = Some(true);
            (false, vec![remote, backup], Some("remote".into()))
        }
        DnsPreset::System => {
            let mut local = DnsServer::udp("local", "system").with_id("dns-preset-local");
            local.preset_managed = Some(true);
            (false, vec![local], Some("local".into()))
        }
    }
}

fn same_server_config(a: &DnsServer, b: &DnsServer) -> bool {
    a.tag == b.tag
        && a.server_type == b.server_type
        && a.address == b.address
        && a.domains == b.domains
        && a.detour == b.detour
        && a.strategy == b.strategy
        && a.expect_ips == b.expect_ips
        && a.client_subnet == b.client_subnet
}

pub(crate) fn matches_builtin_preset_server(server: &DnsServer) -> bool {
    DnsPreset::all()
        .into_iter()
        .flat_map(|preset| preset_spec(preset).1)
        .any(|expected| same_server_config(server, &expected))
}

/// Identify resolver policy independently from the enable switch, Hosts, and custom servers.
pub fn detect_preset(config: &DnsConfig) -> Option<DnsPreset> {
    let managed: Vec<&DnsServer> = config
        .servers
        .iter()
        .filter(|server| server.is_preset_managed())
        .collect();
    DnsPreset::all().into_iter().find(|preset| {
        let (fake_ip, expected, final_server) = preset_spec(*preset);
        config.fake_ip == fake_ip
            && config.final_server == final_server
            && managed.len() == expected.len()
            && managed
                .iter()
                .zip(expected.iter())
                .all(|(actual, expected)| same_server_config(actual, expected))
    })
}

/// Referenced resolvers must be detached before deletion.
pub fn deletion_reason(config: &DnsConfig, tag: &str) -> Option<&'static str> {
    if config.final_server.as_deref() == Some(tag) {
        Some("此服务器是默认 DNS，请先选择其他默认服务器")
    } else if config.fake_ip && config.servers.iter().any(|s| s.tag == tag && s.is_fakeip()) {
        Some("此服务器正在被 Fake-IP 使用，请先关闭 Fake-IP")
    } else {
        None
    }
}

pub fn apply_preset(config: &mut DnsConfig, preset: DnsPreset) {
    let (fake_ip, preset_servers, final_server) = preset_spec(preset);
    let custom_servers: Vec<DnsServer> = config
        .servers
        .drain(..)
        .filter(|server| !server.is_preset_managed())
        .collect();
    let custom_tags: std::collections::HashSet<String> =
        custom_servers.iter().map(|s| s.tag.clone()).collect();
    let (fakeip_servers, regular_preset_servers): (Vec<DnsServer>, Vec<DnsServer>) =
        preset_servers.into_iter().partition(DnsServer::is_fakeip);

    let mut servers = fakeip_servers;
    servers.extend(custom_servers);
    servers.extend(
        regular_preset_servers
            .into_iter()
            .filter(|server| !custom_tags.contains(&server.tag)),
    );

    config.fake_ip = fake_ip;
    if config.fake_ip_range.trim().is_empty() {
        config.fake_ip_range = crate::model::dns::default_fakeip_range();
    }
    config.servers = servers;
    config.final_server = final_server;
}

/// Validation that does not require a running core.
pub fn validate(config: &DnsConfig) -> Vec<String> {
    let mut issues = Vec::new();
    if !config.enabled {
        return issues;
    }
    let mut tags = std::collections::HashSet::new();
    for server in &config.servers {
        if server.tag.trim().is_empty() {
            issues.push("DNS 服务器缺少 tag".into());
        } else if !tags.insert(server.tag.clone()) {
            issues.push(format!("DNS 服务器 tag“{}”重复", server.tag));
        }
        if !server.is_fakeip() && server.address.trim().is_empty() {
            issues.push(format!("DNS 服务器“{}”缺少地址", server.tag));
            continue;
        }
        if !server.is_fakeip() {
            let address = server.address.trim();
            if server.server_type == DnsServerType::Udp
                && address != "system"
                && address != "local"
                && !address.contains(':')
                && address.parse::<std::net::IpAddr>().is_err()
                && !address.contains('.')
            {
                issues.push(format!(
                    "DNS 服务器“{}”的地址看起来无效：{address}",
                    server.tag
                ));
            }
        }
        for domain in &server.domains {
            if domain.trim().is_empty() {
                issues.push(format!("DNS 服务器“{}”包含空域名规则", server.tag));
            }
        }
    }
    if config.fake_ip {
        if config.fake_ip_range.trim().is_empty() {
            issues.push("fake-ip 启用了但没有设置网段".into());
        } else if !valid_ipv4_cidr(&config.fake_ip_range) {
            issues.push(format!("fake-ip 网段无效：{}", config.fake_ip_range));
        }
        if !config.servers.iter().any(|s| s.is_fakeip()) {
            // The adapters synthesize the fakeip server, so this is only a hint.
        }
    }
    for entry in &config.fake_ip_filter {
        if let Err(err) = parse_fake_ip_filter_entry(entry) {
            issues.push(err);
        }
    }
    if let Some(final_tag) = &config.final_server {
        if let Some(server) = config.servers.iter().find(|s| &s.tag == final_tag) {
            if server.is_fakeip() {
                issues.push("final DNS 不能是 fakeip".into());
            }
        } else if !final_tag.is_empty() {
            issues.push(format!("final DNS 服务器“{final_tag}”不存在"));
        }
    }
    for (domain, addresses) in &config.hosts {
        if domain.trim().is_empty() {
            issues.push("hosts 中存在空域名".into());
        }
        if addresses.is_empty() {
            issues.push(format!("hosts 中“{domain}”没有地址"));
        }
    }
    issues
}

fn valid_ipv4_cidr(value: &str) -> bool {
    let Some((ip, prefix)) = value.trim().split_once('/') else {
        return false;
    };
    ip.parse::<std::net::Ipv4Addr>().is_ok()
        && prefix.parse::<u8>().map(|p| p <= 32).unwrap_or(false)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FakeIpFilterPattern {
    Domain(String),
    DomainSuffix(String),
    DomainKeyword(String),
    DomainRegex(String),
    Geosite(String),
    RuleSet(String),
}

fn is_valid_filter_domain(host: &str) -> bool {
    !host.is_empty()
        && !host.contains("..")
        && !host.split('.').any(str::is_empty)
        && host.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_')
        })
}

fn glob_to_domain_regex(pattern: &str) -> String {
    let mut out = String::from("^");
    let rest = if let Some(after_plus_dot) = pattern.strip_prefix("+.") {
        out.push_str("(?:.+\\.)?");
        after_plus_dot
    } else {
        pattern
    };
    for ch in rest.chars() {
        match ch {
            '*' => out.push_str("[^.]+"),
            '+' => out.push_str(".+"),
            other => {
                let mut buf = [0u8; 4];
                out.push_str(&regex::escape(other.encode_utf8(&mut buf)));
            }
        }
    }
    out.push('$');
    out
}

fn strip_ascii_prefix_ignore_case<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    value
        .get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .map(|_| &value[prefix.len()..])
}

pub fn parse_fake_ip_filter_entry(raw: &str) -> std::result::Result<FakeIpFilterPattern, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Fake-IP 过滤规则不能为空".into());
    }
    if let Some(expr) = strip_ascii_prefix_ignore_case(trimmed, "regex:")
        .or_else(|| strip_ascii_prefix_ignore_case(trimmed, "regexp:"))
    {
        let expr = expr.trim();
        if expr.is_empty() {
            return Err(format!("Fake-IP 过滤正则不能为空：{trimmed}"));
        }
        regex::Regex::new(expr).map_err(|err| format!("Fake-IP 过滤正则无效“{trimmed}”：{err}"))?;
        return Ok(FakeIpFilterPattern::DomainRegex(expr.to_string()));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(format!("Fake-IP 过滤规则不能包含空白字符：{trimmed}"));
    }
    if trimmed.contains("://") || trimmed.contains('/') || trimmed.contains('\\') {
        return Err(format!(
            "Fake-IP 过滤规则只支持域名或匹配前缀，不支持 URL 或路径：{trimmed}"
        ));
    }
    if let Some(name) = strip_ascii_prefix_ignore_case(trimmed, "geosite:") {
        let name = name.to_ascii_lowercase();
        if name.is_empty() || name.contains(['*', ':']) {
            return Err(format!("Fake-IP 过滤 geosite 名称无效：{trimmed}"));
        }
        return Ok(FakeIpFilterPattern::Geosite(name));
    }
    if let Some(tag) = strip_ascii_prefix_ignore_case(trimmed, "rule_set:")
        .or_else(|| strip_ascii_prefix_ignore_case(trimmed, "rule-set:"))
    {
        if tag.is_empty() || tag.contains('*') {
            return Err(format!("Fake-IP 过滤规则集标签无效：{trimmed}"));
        }
        return Ok(FakeIpFilterPattern::RuleSet(tag.to_string()));
    }
    if let Some(kw) = strip_ascii_prefix_ignore_case(trimmed, "keyword:") {
        let kw = kw.to_ascii_lowercase();
        if kw.is_empty() {
            return Err(format!("Fake-IP 过滤关键字不能为空：{trimmed}"));
        }
        return Ok(FakeIpFilterPattern::DomainKeyword(kw));
    }
    if let Some(host) = strip_ascii_prefix_ignore_case(trimmed, "full:")
        .or_else(|| strip_ascii_prefix_ignore_case(trimmed, "domain:"))
    {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        if !is_valid_filter_domain(&host) {
            return Err(format!("Fake-IP 过滤域名格式无效：{trimmed}"));
        }
        return Ok(FakeIpFilterPattern::Domain(host));
    }
    if let Some(host) = strip_ascii_prefix_ignore_case(trimmed, "suffix:") {
        let host = host.trim_matches('.').to_ascii_lowercase();
        if !is_valid_filter_domain(&host) {
            return Err(format!("Fake-IP 过滤域名后缀格式无效：{trimmed}"));
        }
        return Ok(FakeIpFilterPattern::DomainSuffix(host));
    }

    let lower = trimmed.trim_end_matches('.').to_ascii_lowercase();
    if lower.is_empty() || lower.chars().all(|c| matches!(c, '*' | '+' | '.')) {
        return Err(format!("Fake-IP 过滤规则过于宽泛或格式无效：{trimmed}"));
    }
    if lower.contains(':') {
        return Err(format!("Fake-IP 过滤规则不支持端口或未知前缀：{trimmed}"));
    }
    if let Some(body) = lower
        .strip_prefix("*.")
        .or_else(|| lower.strip_prefix("+."))
        .or_else(|| lower.strip_prefix('.'))
    {
        if body.is_empty() || body.chars().all(|c| matches!(c, '*' | '+' | '.')) {
            return Err(format!("Fake-IP 过滤规则格式无效：{trimmed}"));
        }
        if !body.contains(['*', '+']) {
            if !is_valid_filter_domain(body) {
                return Err(format!("Fake-IP 过滤域名格式无效：{trimmed}"));
            }
            return Ok(FakeIpFilterPattern::DomainSuffix(body.to_string()));
        }
        let re = glob_to_domain_regex(&lower);
        regex::Regex::new(&re)
            .map_err(|err| format!("Fake-IP 通配符规则无效“{trimmed}”：{err}"))?;
        return Ok(FakeIpFilterPattern::DomainRegex(re));
    }
    if lower.contains(['*', '+']) {
        let re = glob_to_domain_regex(&lower);
        regex::Regex::new(&re)
            .map_err(|err| format!("Fake-IP 通配符规则无效“{trimmed}”：{err}"))?;
        return Ok(FakeIpFilterPattern::DomainRegex(re));
    }
    if !is_valid_filter_domain(&lower) {
        return Err(format!("Fake-IP 过滤域名格式无效：{trimmed}"));
    }
    Ok(FakeIpFilterPattern::Domain(lower))
}

fn canonicalize_fake_ip_filter_entry(raw: &str) -> crate::Result<String> {
    let trimmed = raw.trim();
    parse_fake_ip_filter_entry(trimmed).map_err(crate::Error::config)?;
    if let Some(expr) = strip_ascii_prefix_ignore_case(trimmed, "regex:") {
        return Ok(format!("regex:{}", expr.trim()));
    }
    if let Some(expr) = strip_ascii_prefix_ignore_case(trimmed, "regexp:") {
        return Ok(format!("regexp:{}", expr.trim()));
    }
    if let Some(tag) = strip_ascii_prefix_ignore_case(trimmed, "rule_set:") {
        return Ok(format!("rule_set:{tag}"));
    }
    if let Some(tag) = strip_ascii_prefix_ignore_case(trimmed, "rule-set:") {
        return Ok(format!("rule-set:{tag}"));
    }
    Ok(trimmed.trim_end_matches('.').to_ascii_lowercase())
}

pub fn normalize_fake_ip_filter(
    entries: impl IntoIterator<Item = String>,
) -> crate::Result<Vec<String>> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for raw in entries {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let normalized = canonicalize_fake_ip_filter_entry(trimmed)?;
        if seen.insert(normalized.clone()) {
            out.push(normalized);
        }
    }
    Ok(out)
}

pub fn parse_fake_ip_filter_text(raw: &str) -> crate::Result<Vec<String>> {
    let mut tokens = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if strip_ascii_prefix_ignore_case(trimmed, "regex:").is_some()
            || strip_ascii_prefix_ignore_case(trimmed, "regexp:").is_some()
        {
            tokens.push(trimmed.to_string());
        } else {
            for part in trimmed.split([',', '，']) {
                let token = part.trim();
                if !token.is_empty() {
                    tokens.push(token.to_string());
                }
            }
        }
    }
    normalize_fake_ip_filter(tokens)
}

pub fn fake_ip_filter_matches(filters: &[String], host: &str) -> bool {
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    filters
        .iter()
        .any(|raw| match parse_fake_ip_filter_entry(raw) {
            Ok(FakeIpFilterPattern::Domain(d)) => host == d,
            Ok(FakeIpFilterPattern::DomainSuffix(s)) => {
                host == s || host.ends_with(&format!(".{s}"))
            }
            Ok(FakeIpFilterPattern::DomainKeyword(k)) => host.contains(&k),
            Ok(FakeIpFilterPattern::DomainRegex(expr)) => {
                regex::Regex::new(&expr).is_ok_and(|re| re.is_match(&host))
            }
            Ok(FakeIpFilterPattern::Geosite(geo)) if geo == "cn" => host.ends_with(".cn"),
            Ok(FakeIpFilterPattern::Geosite(_)) | Ok(FakeIpFilterPattern::RuleSet(_)) | Err(_) => {
                false
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_all_presets_but_not_custom_resolvers() {
        for preset in DnsPreset::all() {
            let mut config = DnsConfig::default();
            apply_preset(&mut config, preset);
            config.enabled = false;
            config
                .hosts
                .insert("host.example".into(), vec!["192.0.2.1".into()]);
            assert_eq!(detect_preset(&config), Some(preset));
            config.servers.last_mut().unwrap().address = "192.0.2.2".into();
            assert_eq!(detect_preset(&config), None);
        }
    }

    #[test]
    fn protects_default_and_active_fakeip_resolvers() {
        let mut config = DnsConfig::default();
        assert!(deletion_reason(&config, "local").is_some());
        assert!(deletion_reason(&config, "fakeip").is_some());
        assert!(deletion_reason(&config, "remote").is_none());
        config.fake_ip = false;
        assert!(deletion_reason(&config, "fakeip").is_none());
    }

    #[test]
    fn default_config_is_valid() {
        let config = DnsConfig::default();
        assert!(validate(&config).is_empty(), "{:?}", validate(&config));
    }

    #[test]
    fn duplicate_tags_are_reported() {
        let mut config = DnsConfig::default();
        config.servers.push(DnsServer::udp("cn", "9.9.9.9"));
        assert!(validate(&config).iter().any(|i| i.contains("重复")));
    }

    #[test]
    fn bad_fakeip_range_is_reported() {
        let mut config = DnsConfig::default();
        config.fake_ip_range = "not-a-cidr".into();
        assert!(validate(&config).iter().any(|i| i.contains("fake-ip 网段")));
    }

    #[test]
    fn presets_change_transport() {
        let mut config = DnsConfig::default();
        apply_preset(&mut config, DnsPreset::System);
        assert_eq!(config.servers.len(), 1);
        assert!(!config.fake_ip);
        apply_preset(&mut config, DnsPreset::Encrypted);
        assert!(
            config
                .servers
                .iter()
                .all(|s| s.server_type == DnsServerType::Https)
        );
    }

    #[test]
    fn presets_preserve_custom_servers_hosts_and_legacy_profiles() {
        let mut config = DnsConfig::default();
        config.enabled = false;
        config
            .hosts
            .insert("host.example".into(), vec!["192.0.2.1".into()]);
        config.fake_ip_range = "198.19.0.0/16".into();
        config.fake_ip_filter = vec!["*.corp".into()];
        let mut custom = DnsServer::https("corp", "https://dns.corp.example/dns-query");
        custom.domains = vec!["corp.example".into()];
        config.servers.insert(1, custom.clone());

        for preset in DnsPreset::all() {
            apply_preset(&mut config, preset);
            assert!(!config.enabled);
            assert_eq!(config.hosts["host.example"], ["192.0.2.1"]);
            assert_eq!(config.fake_ip_range, "198.19.0.0/16");
            assert_eq!(config.fake_ip_filter, ["*.corp"]);
            assert!(config.servers.iter().any(|s| s.tag == "corp"));
            assert_eq!(detect_preset(&config), Some(preset));
        }

        // Legacy servers saved without `preset_managed` still separate built-ins from custom.
        let mut legacy = DnsConfig::default();
        apply_preset(&mut legacy, DnsPreset::Split);
        for s in &mut legacy.servers {
            s.preset_managed = None;
        }
        let mut legacy_custom = DnsServer::udp("corp-legacy", "192.0.2.53");
        legacy_custom.preset_managed = None;
        legacy.servers.insert(0, legacy_custom);
        assert_eq!(detect_preset(&legacy), Some(DnsPreset::Split));
        apply_preset(&mut legacy, DnsPreset::System);
        assert!(legacy.servers.iter().any(|s| s.tag == "corp-legacy"));
        assert!(!legacy.servers.iter().any(|s| s.tag == "cn"));
        assert_eq!(detect_preset(&legacy), Some(DnsPreset::System));
    }

    #[test]
    fn fake_ip_filter_parses_normalizes_validates_and_matches() {
        assert_eq!(
            parse_fake_ip_filter_entry("*.LAN.").unwrap(),
            FakeIpFilterPattern::DomainSuffix("lan".into())
        );
        assert_eq!(
            parse_fake_ip_filter_entry("+.msftconnecttest.com").unwrap(),
            FakeIpFilterPattern::DomainSuffix("msftconnecttest.com".into())
        );
        assert_eq!(
            parse_fake_ip_filter_entry("time.windows.com").unwrap(),
            FakeIpFilterPattern::Domain("time.windows.com".into())
        );
        assert_eq!(
            parse_fake_ip_filter_entry("keyword:stun").unwrap(),
            FakeIpFilterPattern::DomainKeyword("stun".into())
        );
        assert_eq!(
            parse_fake_ip_filter_entry("geosite:CN").unwrap(),
            FakeIpFilterPattern::Geosite("cn".into())
        );
        assert_eq!(
            parse_fake_ip_filter_entry("rule_set:Custom-Set").unwrap(),
            FakeIpFilterPattern::RuleSet("Custom-Set".into())
        );
        assert!(matches!(
            parse_fake_ip_filter_entry("*.stun.*.*").unwrap(),
            FakeIpFilterPattern::DomainRegex(_)
        ));
        assert!(matches!(
            parse_fake_ip_filter_entry("regex:^stun\\d{1,3}\\.example\\.com$").unwrap(),
            FakeIpFilterPattern::DomainRegex(_)
        ));

        for bad in [
            "",
            "*",
            "*.",
            "+.",
            "https://example.com",
            "example.com/path",
            "bad domain",
            "regex:[unclosed",
            "example.com:443",
        ] {
            assert!(parse_fake_ip_filter_entry(bad).is_err(), "{bad}");
        }

        let parsed = parse_fake_ip_filter_text(
            "# comment\n; another\n*.LAN， time.windows.com, *.lan\nregex:^srv\\d{1,2}\\.example\\.org$\nrule_set:Custom-Set\n",
        )
        .unwrap();
        assert_eq!(
            parsed,
            vec![
                "*.lan",
                "time.windows.com",
                "regex:^srv\\d{1,2}\\.example\\.org$",
                "rule_set:Custom-Set",
            ]
        );

        assert!(fake_ip_filter_matches(&parsed, "nas.lan"));
        assert!(fake_ip_filter_matches(&parsed, "time.windows.com"));
        assert!(!fake_ip_filter_matches(&parsed, "a.time.windows.com"));
        assert!(fake_ip_filter_matches(&parsed, "srv12.example.org"));

        let mut config = DnsConfig::default();
        config.fake_ip_filter.push("https://bad.example".into());
        assert!(!validate(&config).is_empty());
    }
}
