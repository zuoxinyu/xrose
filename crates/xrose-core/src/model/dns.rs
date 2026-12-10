use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::util::new_id;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DnsServerType {
    #[default]
    Udp,
    Tcp,
    Tls,
    Https,
    Quic,
    H3,
    FakeIp,
}

impl DnsServerType {
    pub fn as_str(&self) -> &'static str {
        match self {
            DnsServerType::Udp => "udp",
            DnsServerType::Tcp => "tcp",
            DnsServerType::Tls => "tls",
            DnsServerType::Https => "https",
            DnsServerType::Quic => "quic",
            DnsServerType::H3 => "h3",
            DnsServerType::FakeIp => "fakeip",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "udp" => Some(DnsServerType::Udp),
            "tcp" => Some(DnsServerType::Tcp),
            "tls" | "dot" => Some(DnsServerType::Tls),
            "https" | "doh" => Some(DnsServerType::Https),
            "quic" | "doq" => Some(DnsServerType::Quic),
            "h3" => Some(DnsServerType::H3),
            "fakeip" | "fake-ip" => Some(DnsServerType::FakeIp),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DnsServer {
    #[serde(default)]
    pub id: String,
    pub tag: String,
    #[serde(default)]
    pub server_type: DnsServerType,
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub detour: Option<String>,
    #[serde(default)]
    pub strategy: Option<String>,
    #[serde(default)]
    pub expect_ips: Vec<String>,
    #[serde(default)]
    pub client_subnet: Option<String>,
    /// `Some(true)` for built-in preset servers, `Some(false)` for explicit user
    /// servers, and `None` for legacy profiles saved before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_managed: Option<bool>,
}

impl DnsServer {
    pub fn udp(tag: &str, address: &str) -> Self {
        Self {
            id: new_id("dns"),
            tag: tag.into(),
            server_type: DnsServerType::Udp,
            address: address.into(),
            domains: Vec::new(),
            detour: None,
            strategy: None,
            expect_ips: Vec::new(),
            client_subnet: None,
            preset_managed: Some(false),
        }
    }
    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = id.into();
        self
    }
    pub fn ensure_id(&mut self) -> bool {
        if self.id.trim().is_empty() {
            self.id = new_id("dns");
            true
        } else {
            false
        }
    }
    pub fn https(tag: &str, address: &str) -> Self {
        Self {
            server_type: DnsServerType::Https,
            ..Self::udp(tag, address)
        }
    }
    pub fn display_address(&self) -> String {
        match self.server_type {
            DnsServerType::Udp | DnsServerType::Tcp => self.address.clone(),
            DnsServerType::Tls => format!("tls://{}", self.address),
            DnsServerType::Https => {
                if self.address.starts_with("https://") {
                    self.address.clone()
                } else {
                    format!("https://{}/dns-query", self.address)
                }
            }
            DnsServerType::Quic => format!("quic://{}", self.address),
            DnsServerType::H3 => format!("h3://{}", self.address),
            DnsServerType::FakeIp => "fakeip".into(),
        }
    }
    /// Explicit node and group detours cannot be reached in direct mode.
    pub fn requires_proxy(&self) -> bool {
        self.detour
            .as_deref()
            .is_some_and(|d| !matches!(d.trim(), "" | "direct"))
    }

    pub fn is_fakeip(&self) -> bool {
        self.server_type == DnsServerType::FakeIp || self.address.trim() == "fakeip"
    }

    pub fn is_preset_managed(&self) -> bool {
        if self.is_fakeip() {
            return true;
        }
        match self.preset_managed {
            Some(managed) => managed,
            None => crate::dns::matches_builtin_preset_server(self),
        }
    }
}

pub fn default_fakeip_range() -> String {
    "198.18.0.0/15".into()
}

pub fn default_fakeip_filter() -> Vec<String> {
    vec!["*.lan".into(), "*.local".into(), "localhost".into()]
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DnsConfig {
    #[serde(default = "crate::model::default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub fake_ip: bool,
    #[serde(default = "default_fakeip_range")]
    pub fake_ip_range: String,
    #[serde(default)]
    pub fake_ip_filter: Vec<String>,
    #[serde(default)]
    pub servers: Vec<DnsServer>,
    #[serde(default)]
    pub hosts: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub final_server: Option<String>,
    #[serde(default)]
    pub independent_cache: bool,
}

impl Default for DnsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            fake_ip: true,
            fake_ip_range: default_fakeip_range(),
            fake_ip_filter: default_fakeip_filter(),
            servers: default_servers(),
            hosts: BTreeMap::new(),
            final_server: Some("local".into()),
            independent_cache: true,
        }
    }
}

impl DnsConfig {
    /// Ensures every DNS server has a non-empty, unique stable identifier.
    pub fn ensure_server_ids(&mut self) -> bool {
        let mut changed = false;
        let mut seen = std::collections::HashSet::new();
        for server in &mut self.servers {
            if server.id.trim().is_empty() || !seen.insert(server.id.clone()) {
                let candidate = match server.tag.as_str() {
                    "fakeip" if server.is_fakeip() => "dns-preset-fakeip".to_string(),
                    "cn" if server.is_preset_managed() => "dns-preset-cn".to_string(),
                    "remote" if server.is_preset_managed() => "dns-preset-remote".to_string(),
                    "local" if server.is_preset_managed() => "dns-preset-local".to_string(),
                    "backup" if server.is_preset_managed() => "dns-preset-backup".to_string(),
                    _ => new_id("dns"),
                };
                server.id = if seen.insert(candidate.clone()) {
                    candidate
                } else {
                    let fresh = new_id("dns");
                    seen.insert(fresh.clone());
                    fresh
                };
                changed = true;
            }
        }
        changed
    }

    pub fn server_by_id(&self, id: &str) -> Option<&DnsServer> {
        self.servers.iter().find(|s| s.id == id)
    }

    pub fn server_by_id_mut(&mut self, id: &str) -> Option<&mut DnsServer> {
        self.servers.iter_mut().find(|s| s.id == id)
    }
}

pub fn default_servers() -> Vec<DnsServer> {
    let mut cn = DnsServer::udp("cn", "223.5.5.5").with_id("dns-preset-cn");
    cn.domains = vec!["geosite:cn".into()];
    cn.detour = Some("direct".into());
    cn.preset_managed = Some(true);

    let mut remote = DnsServer::https("remote", "1.1.1.1").with_id("dns-preset-remote");
    remote.domains = vec!["geosite:geolocation-!cn".into()];
    remote.detour = Some("proxy".into());
    remote.preset_managed = Some(true);

    let mut local = DnsServer::udp("local", "system").with_id("dns-preset-local");
    local.domains = Vec::new();
    local.preset_managed = Some(true);

    let fakeip = DnsServer {
        id: "dns-preset-fakeip".into(),
        tag: "fakeip".into(),
        server_type: DnsServerType::FakeIp,
        address: "fakeip".into(),
        domains: Vec::new(),
        detour: None,
        strategy: None,
        expect_ips: Vec::new(),
        client_subnet: None,
        preset_managed: Some(true),
    };
    vec![fakeip, cn, remote, local]
}

/// Synthesizes a fresh DNS id (used by the UI when adding a server).
pub fn new_server_id() -> String {
    new_id("dns")
}
