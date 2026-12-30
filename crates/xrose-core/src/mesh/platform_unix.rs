//! Read-only route discovery and journaled split DNS on Unix platforms.
use super::{super::coexist::MeshRoute, NetworkBaseline};
use crate::{Error, Result};
use std::{path::Path, process::Command};

fn run(program: &str, args: &[&str]) -> Result<String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|_| Error::other(format!("无法运行 {program}，请安装对应网络工具")))?;
    if !output.status.success() {
        return Err(Error::other(format!(
            "{program} 网络操作失败，请检查权限和系统网络服务"
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(target_os = "linux")]
pub fn baseline_with_proxy_tun(addresses: &[String]) -> Result<NetworkBaseline> {
    let mut result = NetworkBaseline {
        proxy_tun_addresses: addresses.to_vec(),
        ..Default::default()
    };
    let links: Vec<serde_json::Value> =
        serde_json::from_str(&run("ip", &["-j", "address", "show"])?)?;
    for link in &links {
        if link["ifname"] == "lo" {
            continue;
        }
        if let Some(items) = link["addr_info"].as_array() {
            for item in items {
                if let (Some(ip), Some(prefix)) =
                    (item["local"].as_str(), item["prefixlen"].as_u64())
                {
                    result.protected.push(format!("{ip}/{prefix}"));
                }
            }
        }
    }
    if let Some(interface) = linux_tailscale_interface(&links) {
        let routes: Vec<serde_json::Value> =
            serde_json::from_str(&run("ip", &["-j", "-4", "route", "show", "table", "all"])?)?;
        result.mesh_routes = linux_mesh_routes(&routes, interface);
    }
    for family in ["-4", "-6"] {
        let routes: Vec<serde_json::Value> =
            serde_json::from_str(&run("ip", &["-j", family, "route", "show", "default"])?)?;
        for route in routes {
            result
                .defaults
                .push(format!("{family}|{}|{}", route["gateway"], route["dev"]));
        }
    }
    result.defaults.sort();
    Ok(result)
}

// The embedded Tailscale TUN has a dedicated address. Match the actual
// interface rather than treating every VPN or proxy TUN as another mesh.
#[cfg(any(target_os = "linux", test))]
fn linux_tailscale_interface(links: &[serde_json::Value]) -> Option<&str> {
    links.iter().find_map(|link| {
        let name = link["ifname"].as_str()?;
        let addresses = link["addr_info"].as_array()?;
        addresses
            .iter()
            .any(|addr| is_tailscale_address(addr["local"].as_str().unwrap_or_default()))
            .then_some(name)
    })
}

fn is_tailscale_address(ip: &str) -> bool {
    super::super::TAILSCALE_TUN_ADDRESS
        .split_once('/')
        .is_some_and(|(local, _)| local == ip)
}

#[cfg(any(target_os = "linux", test))]
fn linux_mesh_routes(routes: &[serde_json::Value], interface: &str) -> Vec<MeshRoute> {
    routes
        .iter()
        .filter(|route| route["dev"] == interface)
        .filter_map(|route| {
            let dst = route["dst"].as_str()?;
            let cidr = if dst.contains('/') {
                dst.to_owned()
            } else {
                format!("{dst}/32")
            };
            mesh_route(interface, &cidr)
        })
        .collect()
}

fn mesh_route(interface: &str, cidr: &str) -> Option<MeshRoute> {
    let net = cidr.parse::<ipnet::Ipv4Net>().ok()?;
    (net.prefix_len() != 0).then(|| MeshRoute {
        interface: interface.to_owned(),
        cidr: net.trunc().to_string(),
    })
}

#[cfg(any(target_os = "macos", test))]
fn mac_tailscale_interface(interfaces: &str) -> Option<&str> {
    let mut current = None;
    for line in interfaces.lines() {
        if !line.starts_with(char::is_whitespace) {
            current = line.split_once(':').map(|(name, _)| name);
        } else {
            let mut fields = line.split_whitespace();
            if fields.next() == Some("inet") && fields.next().is_some_and(is_tailscale_address) {
                return current;
            }
        }
    }
    None
}

#[cfg(any(target_os = "macos", test))]
fn mac_mesh_route(fields: &[&str], interface: &str) -> Option<MeshRoute> {
    if *fields.get(3)? != interface {
        return None;
    }
    mesh_route(interface, &mac_route(fields[0])?)
}

#[cfg(target_os = "macos")]
pub fn baseline_with_proxy_tun(addresses: &[String]) -> Result<NetworkBaseline> {
    let mut result = NetworkBaseline {
        proxy_tun_addresses: addresses.to_vec(),
        ..Default::default()
    };
    let interfaces = run("/sbin/ifconfig", &["-a"])?;
    let tailscale = mac_tailscale_interface(&interfaces);
    for line in interfaces.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if let Some(address) = mac_ipv4_address(line) {
            result.protected.push(address);
        } else if fields.first() == Some(&"inet6") {
            if let Some(index) = fields.iter().position(|v| *v == "prefixlen") {
                if let Some(prefix) = fields.get(index + 1) {
                    result.protected.push(format!(
                        "{}/{}",
                        fields[1].split('%').next().unwrap_or(""),
                        prefix
                    ));
                }
            }
        }
    }
    for family in ["inet", "inet6"] {
        let routes = run("/usr/sbin/netstat", &["-rn", "-f", family])?;
        for line in routes.lines() {
            let fields: Vec<_> = line.split_whitespace().collect();
            if family == "inet"
                && let Some(interface) = tailscale
                && let Some(route) = mac_mesh_route(&fields, interface)
            {
                result.mesh_routes.push(route);
            }
            if fields.first() == Some(&"default") && fields.len() >= 4 {
                // Scoped defaults of unrelated VPN interfaces are not global defaults.
                if !fields[2].contains('I') {
                    result
                        .defaults
                        .push(format!("{family}|{}|{}", fields[1], fields[3]));
                }
            }
        }
    }
    result.defaults.sort();
    Ok(result)
}

#[cfg(any(target_os = "macos", test))]
fn mac_ipv4_address(line: &str) -> Option<String> {
    let fields: Vec<_> = line.split_whitespace().collect();
    if fields.first() != Some(&"inet") {
        return None;
    }
    let ip = fields.get(1)?.parse::<std::net::Ipv4Addr>().ok()?;
    if ip.is_loopback() {
        return None;
    }
    // Point-to-point interfaces include "--> peer" before the netmask.
    let mask = fields.get(fields.iter().position(|v| *v == "netmask")? + 1)?;
    let mask = u32::from_str_radix(mask.trim_start_matches("0x"), 16).ok()?;
    let prefix = mask.leading_ones();
    if mask.count_ones() != prefix {
        return None;
    }
    Some(format!("{ip}/{prefix}"))
}

#[cfg(target_os = "linux")]
pub fn interface_routes(interface: &str) -> Result<Vec<String>> {
    let mut result = Vec::new();
    for family in ["-4", "-6"] {
        let routes: Vec<serde_json::Value> = serde_json::from_str(&run(
            "ip",
            &[
                "-j", family, "route", "show", "table", "all", "dev", interface,
            ],
        )?)?;
        for route in routes {
            if let Some(dst) = route["dst"].as_str() {
                result.push(if dst == "default" {
                    if family == "-4" { "0.0.0.0/0" } else { "::/0" }.into()
                } else if dst.contains('/') {
                    dst.into()
                } else {
                    format!("{dst}/{}", if family == "-4" { 32 } else { 128 })
                });
            }
        }
    }
    Ok(result)
}

#[cfg(target_os = "macos")]
pub fn interface_routes(interface: &str) -> Result<Vec<String>> {
    let mut result = Vec::new();
    for family in ["inet", "inet6"] {
        let routes = run("/usr/sbin/netstat", &["-rn", "-f", family])?;
        for line in routes.lines() {
            let fields: Vec<_> = line.split_whitespace().collect();
            if fields.len() >= 4 && fields[3] == interface {
                if let Some(net) = mac_route(fields[0]) {
                    result.push(net);
                }
            }
        }
    }
    Ok(result)
}

#[cfg(any(target_os = "macos", test))]
fn mac_route(value: &str) -> Option<String> {
    if value == "default" {
        return Some("0.0.0.0/0".into());
    }
    let (ip, prefix) = value
        .split_once('/')
        .map_or((value, None), |(a, b)| (a, Some(b)));
    let ip = ip.split('%').next()?;
    if ip.contains(':') {
        return Some(format!("{ip}/{}", prefix.unwrap_or("128")));
    }
    let mut parts = ip.split('.').collect::<Vec<_>>();
    let inferred = (parts.len() * 8).to_string();
    while parts.len() < 4 {
        parts.push("0");
    }
    let result = format!("{}/{}", parts.join("."), prefix.unwrap_or(&inferred));
    result
        .parse::<ipnet::IpNet>()
        .ok()
        .map(|net| net.to_string())
}

pub fn install_ipv6_routes(interface: &str, cidrs: &[String]) -> Result<()> {
    #[cfg(target_os = "linux")]
    for cidr in cidrs {
        run("ip", &["-6", "route", "replace", cidr, "dev", interface])?;
    }
    #[cfg(target_os = "macos")]
    for cidr in cidrs {
        if run(
            "/sbin/route",
            &["-n", "add", "-inet6", "-net", cidr, "-interface", interface],
        )
        .is_err()
        {
            run(
                "/sbin/route",
                &[
                    "-n",
                    "change",
                    "-inet6",
                    "-net",
                    cidr,
                    "-interface",
                    interface,
                ],
            )?;
        }
    }
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum DnsUnixJournal {
    WithInterface(String, String, String),
    Legacy(String, String),
}

pub fn set_dns(root: &Path, id: &str, interface: &str, suffix: &str, address: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let _ = interface;
        let path = Path::new("/etc/resolver").join(suffix);
        let content = format!("# Xrose mesh {id}\nnameserver {address}\n");
        crate::util::atomic_write_json(&root.join("dns-unix.json"), &(suffix, address, interface))?;
        std::fs::create_dir_all("/etc/resolver")?;
        use std::io::Write;
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => file.write_all(content.as_bytes())?,
            Err(_) if std::fs::read_to_string(&path).ok().as_deref() == Some(&content) => {}
            Err(_) => {
                return Err(Error::other(
                    "该 DNS 后缀已由其他程序管理，请检查 /etc/resolver",
                ));
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        let _ = id;
        // Detect unavailable resolved before journaling an interface mutation,
        // so missing DNS integration can degrade to IP/proxy access.
        run("resolvectl", &["status"])?;
        crate::util::atomic_write_json(&root.join("dns-unix.json"), &(suffix, address, interface))?;
        run("resolvectl", &["default-route", interface, "no"])?;
        run("resolvectl", &["domain", interface, &format!("~{suffix}")])?;
        run("resolvectl", &["dns", interface, address])?;
    }
    Ok(())
}

pub fn cleanup_dns(root: &Path, id: &str) -> Result<()> {
    let journal = root.join("dns-unix.json");
    if !journal.exists() {
        return Ok(());
    }
    let parsed: DnsUnixJournal = serde_json::from_slice(&std::fs::read(&journal)?)?;
    let (suffix, address, recorded_interface) = match parsed {
        DnsUnixJournal::WithInterface(suffix, address, interface) => {
            (suffix, address, Some(interface))
        }
        DnsUnixJournal::Legacy(suffix, address) => (suffix, address, None),
    };
    if !super::super::coexist::valid_suffix(&suffix)
        || !address
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
    {
        return Err(Error::other("DNS 恢复记录无效"));
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (id, recorded_interface);
        let path = Path::new("/etc/resolver").join(&suffix);
        if std::fs::read_to_string(&path).ok().as_deref()
            == Some(&format!("# Xrose mesh {id}\nnameserver {address}\n"))
        {
            std::fs::remove_file(path)?;
        }
    }
    #[cfg(target_os = "linux")]
    {
        let interface = recorded_interface.unwrap_or_else(|| {
            super::super::MeshProfile {
                id: id.into(),
                provider: super::super::MeshProvider::Tailscale,
                ..Default::default()
            }
            .interface_name()
        });
        if Path::new("/sys/class/net").join(&interface).exists() {
            run("resolvectl", &["revert", &interface])?;
        }
    }
    std::fs::remove_file(journal)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn linux_collects_tailscale_subnets_across_policy_tables() {
        let links = [
            serde_json::json!({"ifname":"tun0","addr_info":[{"local":"192.0.2.1"}]}),
            serde_json::json!({"ifname":"xmts0001","addr_info":[{"local":"10.255.253.1"}]}),
        ];
        let iface = linux_tailscale_interface(&links).unwrap();
        assert_eq!(iface, "xmts0001");
        let routes = [
            serde_json::json!({"dev":iface,"dst":"100.64.0.0/10","table":2022}),
            serde_json::json!({"dev":iface,"dst":"198.51.100.0/24"}),
            serde_json::json!({"dev":iface,"dst":"203.0.113.7"}),
            serde_json::json!({"dev":iface,"dst":"default"}),
            serde_json::json!({"dev":"tun0","dst":"192.0.2.0/24"}),
        ];
        let found = linux_mesh_routes(&routes, iface);
        assert_eq!(
            found.iter().map(|r| r.cidr.as_str()).collect::<Vec<_>>(),
            ["100.64.0.0/10", "198.51.100.0/24", "203.0.113.7/32"]
        );
    }

    #[test]
    fn mac_collects_only_the_embedded_tailscale_tunnel_routes() {
        let interfaces = "utun3: flags=0\n\tinet 192.0.2.1 --> 192.0.2.1 netmask 0xffffffff\n\
                          utun142: flags=0\n\tinet 10.255.253.1 --> 10.255.253.1 netmask 0xfffffffc";
        let iface = mac_tailscale_interface(interfaces).unwrap();
        assert_eq!(iface, "utun142");
        let route = |dst, dev| mac_mesh_route(&[dst, "link#7", "UCS", dev], iface);
        assert_eq!(route("100.64/10", iface).unwrap().cidr, "100.64.0.0/10");
        assert_eq!(route("198.51.100", iface).unwrap().cidr, "198.51.100.0/24");
        assert!(route("default", iface).is_none());
        assert!(route("192.0.2", "utun3").is_none());
    }

    #[test]
    fn discovers_both_broadcast_and_point_to_point_ipv4_addresses() {
        assert_eq!(
            mac_ipv4_address("inet 192.168.1.5 netmask 0xffffff00 broadcast 192.168.1.255"),
            Some("192.168.1.5/24".into())
        );
        assert_eq!(
            mac_ipv4_address("inet 100.64.1.2 --> 100.64.1.2 netmask 0xffffffff"),
            Some("100.64.1.2/32".into())
        );
        assert!(mac_ipv4_address("inet 127.0.0.1 netmask 0xff000000").is_none());
        assert!(mac_ipv4_address("inet 10.0.0.1 netmask 0xff00ff00").is_none());
    }
    #[test]
    fn parses_bsd_compact_and_scoped_routes() {
        assert_eq!(mac_route("10.126.126"), Some("10.126.126.0/24".into()));
        assert_eq!(mac_route("100.64/10"), Some("100.64.0.0/10".into()));
        assert_eq!(mac_route("fe80::%utun123/64"), Some("fe80::/64".into()));
        assert_eq!(mac_route("default"), Some("0.0.0.0/0".into()));
        assert!(mac_route("garbage").is_none());
    }
    #[test]
    fn parses_legacy_and_interface_scoped_unix_dns_journals() {
        let legacy: DnsUnixJournal =
            serde_json::from_str(r#"["example.ts.net","127.0.0.153"]"#).unwrap();
        assert!(matches!(
            legacy,
            DnsUnixJournal::Legacy(sfx, addr) if sfx == "example.ts.net" && addr == "127.0.0.153"
        ));
        let scoped: DnsUnixJournal =
            serde_json::from_str(r#"["corp.et.net","127.0.0.154","xmet0001"]"#).unwrap();
        assert!(matches!(
            scoped,
            DnsUnixJournal::WithInterface(sfx, addr, iface)
                if sfx == "corp.et.net" && addr == "127.0.0.154" && iface == "xmet0001"
        ));
    }
}
