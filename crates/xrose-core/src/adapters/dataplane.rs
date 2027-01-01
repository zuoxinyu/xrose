//! Unified data-plane backend interface and capability queries.
//!
//! Converges core-specific compilation, validation, live selection, telemetry
//! polling, version gating, and compiled-JSON helpers behind [`DataPlane`] so
//! `CoreManager`, `AppService`, and UI code do not branch on [`CoreKind`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::AsyncReadExt;

use crate::core::process::run_capture;
use crate::error::{Error, Result};
use crate::failed_connections::FailedConnectionTracker;
use crate::model::{AppModel, Capabilities, CoreKind, GroupKind, Matchers, SwitchMode, WorkMode};
use crate::route::ConnectionInfo;
use crate::runtime::{ClashClient, ClashConnection, ClashProxy, TrafficSample, XrayStatsClient};
use crate::service::ConfigState;
use crate::settings::{OutboundInterfaceMode, Settings};

use super::{
    CompileContext, CompiledConfig, CoreAdapter, ResolvedOutboundInterface, SingBoxAdapter,
    ValidationReport, XrayAdapter, resolve_rule_set, singbox, validate, xray,
};

/// Whether a configuration or selector update was applied live in place or
/// requires restarting the data-plane process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyMode {
    Live,
    Restart,
}

/// Runtime telemetry snapshot collected from a running data-plane backend.
#[derive(Debug, Clone, Default)]
pub struct RuntimeSample {
    pub traffic: TrafficSample,
    pub connections: Vec<ClashConnection>,
    pub proxies: BTreeMap<String, ClashProxy>,
}

/// Handle describing a running data-plane instance for live control and polling.
pub trait Running: Send + Sync {
    fn core(&self) -> CoreKind;
    fn api_port(&self) -> u16;
    fn stats_port(&self) -> u16;
    fn binary_path(&self) -> Option<&Path>;
}

/// Concrete [`Running`] handle backed by an external core process.
#[derive(Debug, Clone)]
pub struct ExternalRunning {
    core: CoreKind,
    api_port: u16,
    stats_port: u16,
    binary_path: Option<PathBuf>,
}

impl ExternalRunning {
    pub fn new(
        core: CoreKind,
        api_port: u16,
        stats_port: u16,
        binary_path: Option<PathBuf>,
    ) -> Self {
        Self {
            core,
            api_port,
            stats_port,
            binary_path,
        }
    }
}

impl Running for ExternalRunning {
    fn core(&self) -> CoreKind {
        self.core
    }

    fn api_port(&self) -> u16 {
        self.api_port
    }

    fn stats_port(&self) -> u16 {
        self.stats_port
    }

    fn binary_path(&self) -> Option<&Path> {
        self.binary_path.as_deref()
    }
}

/// Core-agnostic data-plane backend contract implemented by each adapter.
#[async_trait]
pub trait DataPlane: Send + Sync {
    fn kind(&self) -> CoreKind;

    /// Returns static upper-bound capabilities when `version` is `None`, or
    /// version-gated capabilities for a specific detected binary version.
    fn capabilities(&self, version: Option<&semver::Version>) -> Capabilities;

    fn compile(&self, cfg: &ConfigState, ctx: &CompileContext) -> Result<CompiledConfig> {
        self.compile_model(&cfg.model, &cfg.settings, ctx)
    }

    fn compile_model(
        &self,
        model: &AppModel,
        settings: &Settings,
        ctx: &CompileContext,
    ) -> Result<CompiledConfig>;

    async fn validate(&self, binary: &Path, config_path: &Path) -> Result<ValidationReport>;

    async fn start(&self, compiled: &CompiledConfig) -> Result<Box<dyn Running>>;

    /// Returns [`ApplyMode::Live`] when the backend can swap configuration in
    /// place, or [`ApplyMode::Restart`] when the caller must restart the core.
    async fn apply(&self, running: &mut dyn Running, next: &CompiledConfig) -> Result<ApplyMode>;

    /// Applies a selector switch when supported live, or returns
    /// [`ApplyMode::Restart`] when a config reload is required.
    async fn select(&self, running: &dyn Running, group: &str, node: &str) -> Result<ApplyMode>;

    async fn poll(&self, running: &dyn Running) -> Result<RuntimeSample>;

    fn run_args(&self, config_path: &Path) -> Vec<String>;

    fn has_tun_inbound(&self, config: &Value) -> bool;

    fn selector_defaults<'a>(&self, compiled: &'a CompiledConfig) -> Vec<(&'a str, &'a str)>;

    fn has_persisted_selectors(&self, compiled: &CompiledConfig) -> bool {
        !self.selector_defaults(compiled).is_empty()
    }

    fn record_selector_default(
        &self,
        compiled: &mut CompiledConfig,
        group_tag: &str,
        target_tag: &str,
    ) -> bool;

    async fn detect_version(&self, binary: &Path) -> Option<semver::Version>;

    async fn check_binary_requirements(
        &self,
        binary: &Path,
        model: &AppModel,
        uses_tun: bool,
    ) -> Result<Option<semver::Version>>;

    fn settings_require_reload(&self, new: &Settings, old: &Settings, model: &AppModel) -> bool;

    fn configure_probe_interface(
        &self,
        config: &mut Value,
        interface: Option<&str>,
        bypass_tun: bool,
        is_direct: bool,
        mode: OutboundInterfaceMode,
    );

    fn observe_failure_log(
        &self,
        tracker: &mut FailedConnectionTracker,
        line: &str,
        model: &AppModel,
        now: i64,
    );

    async fn match_cached_rule_set(
        &self,
        binary: &Path,
        rule_sets_dir: &Path,
        model: &AppModel,
        matchers: &Matchers,
        info: &ConnectionInfo,
    ) -> Option<bool>;
}

struct XrayDataPlane;
struct SingBoxDataPlane;

static XRAY_DATAPLANE: XrayDataPlane = XrayDataPlane;
static SINGBOX_DATAPLANE: SingBoxDataPlane = SingBoxDataPlane;

pub fn dataplane_for(core: CoreKind) -> &'static dyn DataPlane {
    match core {
        CoreKind::Xray => &XRAY_DATAPLANE,
        CoreKind::SingBox => &SINGBOX_DATAPLANE,
    }
}

#[async_trait]
impl DataPlane for XrayDataPlane {
    fn kind(&self) -> CoreKind {
        CoreKind::Xray
    }

    fn capabilities(&self, version: Option<&semver::Version>) -> Capabilities {
        let native_tun = version.is_none_or(|v| xray::is_xray_at_least(Some(v), 26, 6, 27));
        Capabilities {
            native_tun,
            native_selector: false,
            native_urltest: true,
            native_rule_set: true,
            hysteria2: true,
            tuic: false,
            anytls: false,
            wireguard: true,
            openvpn: false,
            openconnect: false,
            clash_connections: false,
            fake_ip: false,
            dns_split: true,
            process_rules: true,
            split_mixed_inbound_ports: true,
            clash_api: false,
            rich_failure_telemetry: false,
            tun_coexists_with_exit_gateway: false,
            bundled_geo_assets: true,
            srs_rule_set: false,
            vpn_control_api: false,
            singbox_only_protocols: false,
            xhttp_transport: true,
            kcp_transport: true,
            vless_encryption: true,
            probe_preresolves_entry_hop: true,
        }
    }

    fn compile_model(
        &self,
        model: &AppModel,
        settings: &Settings,
        ctx: &CompileContext,
    ) -> Result<CompiledConfig> {
        XrayAdapter.compile(model, settings, ctx)
    }

    async fn validate(&self, binary: &Path, config_path: &Path) -> Result<ValidationReport> {
        validate(CoreKind::Xray, binary, config_path).await
    }

    async fn start(&self, compiled: &CompiledConfig) -> Result<Box<dyn Running>> {
        Ok(Box::new(ExternalRunning::new(compiled.core, 0, 0, None)))
    }

    async fn apply(&self, _running: &mut dyn Running, _next: &CompiledConfig) -> Result<ApplyMode> {
        Ok(ApplyMode::Restart)
    }

    async fn select(&self, _running: &dyn Running, _group: &str, _node: &str) -> Result<ApplyMode> {
        Ok(ApplyMode::Restart)
    }

    async fn poll(&self, running: &dyn Running) -> Result<RuntimeSample> {
        let Some(binary) = running.binary_path() else {
            return Ok(RuntimeSample::default());
        };
        let traffic = XrayStatsClient::new(binary.to_path_buf(), running.stats_port())
            .query()
            .await?;
        Ok(RuntimeSample {
            traffic: TrafficSample {
                at_ms: crate::util::now_unix() * 1000,
                up_speed: 0,
                down_speed: 0,
                up_total: traffic.uplink,
                down_total: traffic.downlink,
            },
            connections: Vec::new(),
            proxies: BTreeMap::new(),
        })
    }

    fn run_args(&self, config_path: &Path) -> Vec<String> {
        vec![
            "run".into(),
            "-config".into(),
            config_path.display().to_string(),
        ]
    }

    fn has_tun_inbound(&self, config: &Value) -> bool {
        config["inbounds"]
            .as_array()
            .is_some_and(|items| items.iter().any(|i| i["protocol"] == "tun"))
    }

    fn selector_defaults<'a>(&self, _compiled: &'a CompiledConfig) -> Vec<(&'a str, &'a str)> {
        Vec::new()
    }

    fn has_persisted_selectors(&self, _compiled: &CompiledConfig) -> bool {
        false
    }

    fn record_selector_default(
        &self,
        _compiled: &mut CompiledConfig,
        _group_tag: &str,
        _target_tag: &str,
    ) -> bool {
        false
    }

    async fn detect_version(&self, binary: &Path) -> Option<semver::Version> {
        crate::core::binary::xray_version(binary).await
    }

    async fn check_binary_requirements(
        &self,
        binary: &Path,
        _model: &AppModel,
        uses_tun: bool,
    ) -> Result<Option<semver::Version>> {
        let version = crate::core::binary::xray_version(binary).await;
        if uses_tun
            && !version
                .as_ref()
                .is_some_and(|v| self.capabilities(Some(v)).native_tun)
        {
            return Err(Error::binary(
                "Xray 自动 TUN 需要 26.6.27 或更新版本，请在设置中更新内核",
            ));
        }
        Ok(version)
    }

    fn settings_require_reload(&self, new: &Settings, old: &Settings, model: &AppModel) -> bool {
        if new.log_level.xray() != old.log_level.xray() || new.stats_port != old.stats_port {
            return true;
        }
        let has_auto = model.groups.iter().any(|g| {
            g.enabled
                && g.switch_mode() == SwitchMode::GroupDefault
                && matches!(g.kind, GroupKind::UrlTest | GroupKind::Fallback)
                && g.members
                    .iter()
                    .filter_map(|id| model.node(id))
                    .any(|n| n.usable_with(CoreKind::Xray))
        });
        has_auto
            && (new.urltest_url != old.urltest_url
                || new.urltest_interval_secs.max(30) != old.urltest_interval_secs.max(30))
    }

    fn configure_probe_interface(
        &self,
        config: &mut Value,
        interface: Option<&str>,
        _bypass_tun: bool,
        _is_direct: bool,
        _mode: OutboundInterfaceMode,
    ) {
        if let Some(interface) = interface {
            xray::bind_probe_interface(config, interface);
        }
    }

    fn observe_failure_log(
        &self,
        tracker: &mut FailedConnectionTracker,
        line: &str,
        model: &AppModel,
        now: i64,
    ) {
        tracker.observe_xray_line(line, model, now);
    }

    async fn match_cached_rule_set(
        &self,
        _binary: &Path,
        _rule_sets_dir: &Path,
        _model: &AppModel,
        _matchers: &Matchers,
        _info: &ConnectionInfo,
    ) -> Option<bool> {
        None
    }
}

#[async_trait]
impl DataPlane for SingBoxDataPlane {
    fn kind(&self) -> CoreKind {
        CoreKind::SingBox
    }

    fn capabilities(&self, version: Option<&semver::Version>) -> Capabilities {
        let has_vpn = version.is_none_or(|v| *v >= semver::Version::new(1, 14, 0));
        Capabilities {
            native_tun: true,
            native_selector: true,
            native_urltest: true,
            native_rule_set: true,
            hysteria2: true,
            tuic: true,
            anytls: true,
            wireguard: true,
            openvpn: has_vpn,
            openconnect: has_vpn,
            clash_connections: true,
            fake_ip: true,
            dns_split: true,
            process_rules: true,
            split_mixed_inbound_ports: false,
            clash_api: true,
            rich_failure_telemetry: true,
            tun_coexists_with_exit_gateway: true,
            bundled_geo_assets: false,
            srs_rule_set: true,
            vpn_control_api: has_vpn,
            singbox_only_protocols: true,
            xhttp_transport: false,
            kcp_transport: false,
            vless_encryption: false,
            probe_preresolves_entry_hop: false,
        }
    }

    fn compile_model(
        &self,
        model: &AppModel,
        settings: &Settings,
        ctx: &CompileContext,
    ) -> Result<CompiledConfig> {
        SingBoxAdapter.compile(model, settings, ctx)
    }

    async fn validate(&self, binary: &Path, config_path: &Path) -> Result<ValidationReport> {
        validate(CoreKind::SingBox, binary, config_path).await
    }

    async fn start(&self, compiled: &CompiledConfig) -> Result<Box<dyn Running>> {
        Ok(Box::new(ExternalRunning::new(compiled.core, 0, 0, None)))
    }

    async fn apply(&self, _running: &mut dyn Running, _next: &CompiledConfig) -> Result<ApplyMode> {
        Ok(ApplyMode::Restart)
    }

    async fn select(&self, running: &dyn Running, group: &str, node: &str) -> Result<ApplyMode> {
        ClashClient::new(running.api_port(), "")
            .select(group, node)
            .await?;
        Ok(ApplyMode::Live)
    }

    async fn poll(&self, running: &dyn Running) -> Result<RuntimeSample> {
        let client = ClashClient::new(running.api_port(), "");
        let connections = client.connections().await?;
        let proxies = client
            .proxies()
            .await
            .map(|r| r.proxies)
            .unwrap_or_default();
        Ok(RuntimeSample {
            traffic: TrafficSample {
                at_ms: crate::util::now_unix() * 1000,
                up_speed: 0,
                down_speed: 0,
                up_total: connections.upload_total,
                down_total: connections.download_total,
            },
            connections: connections.connections,
            proxies,
        })
    }

    fn run_args(&self, config_path: &Path) -> Vec<String> {
        vec!["run".into(), "-c".into(), config_path.display().to_string()]
    }

    fn has_tun_inbound(&self, config: &Value) -> bool {
        config["inbounds"]
            .as_array()
            .is_some_and(|items| items.iter().any(|i| i["type"] == "tun"))
    }

    fn selector_defaults<'a>(&self, compiled: &'a CompiledConfig) -> Vec<(&'a str, &'a str)> {
        singbox::selector_defaults(compiled).collect()
    }

    fn has_persisted_selectors(&self, compiled: &CompiledConfig) -> bool {
        singbox::selector_defaults(compiled).next().is_some()
    }

    fn record_selector_default(
        &self,
        compiled: &mut CompiledConfig,
        group_tag: &str,
        target_tag: &str,
    ) -> bool {
        let mut updated = false;
        if let Some(outbounds) = compiled.json["outbounds"].as_array_mut() {
            for outbound in outbounds {
                if outbound["type"] == "selector"
                    && outbound["tag"] == group_tag
                    && outbound["outbounds"]
                        .as_array()
                        .is_some_and(|members| members.iter().any(|m| m == target_tag))
                {
                    outbound["default"] = serde_json::json!(target_tag);
                    updated = true;
                }
            }
        }
        updated
    }

    async fn detect_version(&self, _binary: &Path) -> Option<semver::Version> {
        None
    }

    async fn check_binary_requirements(
        &self,
        binary: &Path,
        model: &AppModel,
        _uses_tun: bool,
    ) -> Result<Option<semver::Version>> {
        if model.work_mode != WorkMode::Proxy
            || !model.nodes.iter().any(|n| n.enabled && n.protocol.is_vpn())
        {
            return Ok(None);
        }
        let (status, output) =
            run_capture(binary, &["version".into()], Duration::from_secs(5)).await?;
        let detected = regex::Regex::new(r"\b(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)")
            .unwrap()
            .captures(&output)
            .and_then(|c| semver::Version::parse(&c[1]).ok());
        if status != 0 || detected.is_none() {
            return Err(Error::binary(
                "无法确认 sing-box 版本；OpenVPN / OpenConnect 需要 1.14.0 或更新版本",
            ));
        }
        Ok(detected)
    }

    fn settings_require_reload(&self, new: &Settings, old: &Settings, model: &AppModel) -> bool {
        if new.log_level.singbox() != old.log_level.singbox() || new.api_port != old.api_port {
            return true;
        }
        let has_auto = model.groups.iter().any(|g| {
            g.enabled
                && g.switch_mode() == SwitchMode::GroupDefault
                && matches!(g.kind, GroupKind::UrlTest | GroupKind::Fallback)
                && g.url.is_none()
                && g.members
                    .iter()
                    .filter_map(|id| model.node(id))
                    .any(|n| n.usable_with(CoreKind::SingBox))
        });
        has_auto && new.urltest_url != old.urltest_url
    }

    fn configure_probe_interface(
        &self,
        config: &mut Value,
        interface: Option<&str>,
        bypass_tun: bool,
        is_direct: bool,
        mode: OutboundInterfaceMode,
    ) {
        if let Some(interface) = interface {
            if bypass_tun {
                singbox::bind_probe_interface(config, interface, is_direct);
            } else {
                singbox::apply_probe_outbound_interface(
                    config,
                    &ResolvedOutboundInterface::Explicit(interface.to_owned()),
                );
            }
        } else if mode == OutboundInterfaceMode::SystemRouting {
            singbox::apply_probe_outbound_interface(
                config,
                &ResolvedOutboundInterface::SystemRouting,
            );
        }
    }

    fn observe_failure_log(
        &self,
        tracker: &mut FailedConnectionTracker,
        line: &str,
        model: &AppModel,
        now: i64,
    ) {
        tracker.observe_singbox_line(line, model, now);
    }

    async fn match_cached_rule_set(
        &self,
        binary: &Path,
        rule_sets_dir: &Path,
        model: &AppModel,
        matchers: &Matchers,
        info: &ConnectionInfo,
    ) -> Option<bool> {
        let mut targets = Vec::new();
        if let Some(domain) = &info.domain {
            targets.push(domain.clone());
        }
        if let Some(ip) = info.destination_ip {
            let ip = ip.to_string();
            if !targets.contains(&ip) {
                targets.push(ip);
            }
        }
        let tags = matchers
            .rule_sets
            .iter()
            .cloned()
            .chain(matchers.geosites.iter().map(|s| format!("geosite-{s}")))
            .chain(matchers.geoips.iter().map(|s| format!("geoip-{s}")));
        let mut complete = !targets.is_empty();
        for tag in tags {
            let Some(set) = resolve_rule_set(model, &tag) else {
                complete = false;
                continue;
            };
            if tag.contains(['/', '\\']) {
                return None;
            }
            let path = rule_sets_dir.join(format!("{tag}.srs"));
            if !path.is_file() {
                complete = false;
                continue;
            }
            for target in &targets {
                let mut command = tokio::process::Command::new(binary);
                #[cfg(windows)]
                command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
                command.kill_on_drop(true);
                let mut child = command
                    .args(["rule-set", "match", "--format", set.format.as_str(), "--"])
                    .arg(&path)
                    .arg(target)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn()
                    .ok()?;
                let mut prefix = [0; 12];
                let mut stderr = child.stderr.take()?;
                if stderr.read_exact(&mut prefix).await.is_ok() && &prefix == b"match rules." {
                    return Some(true);
                }
                drop(stderr);
                complete &= child.wait().await.ok()?.success();
            }
        }
        complete.then_some(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::CompiledProxySelection;
    use serde_json::json;

    #[test]
    fn capabilities_version_gating_covers_xray_tun_and_singbox_vpn() {
        let xray = dataplane_for(CoreKind::Xray);
        assert!(xray.capabilities(None).native_tun);
        assert!(
            !xray
                .capabilities(Some(&semver::Version::new(26, 6, 26)))
                .native_tun
        );
        assert!(
            xray.capabilities(Some(&semver::Version::new(26, 6, 27)))
                .native_tun
        );
        assert!(
            xray.capabilities(Some(&semver::Version::parse("26.6.27-custom").unwrap()))
                .native_tun
        );
        assert!(xray.capabilities(None).split_mixed_inbound_ports);
        assert!(xray.capabilities(None).bundled_geo_assets);
        assert!(!xray.capabilities(None).clash_api);

        let sb = dataplane_for(CoreKind::SingBox);
        assert!(sb.capabilities(None).openvpn);
        assert!(sb.capabilities(None).openconnect);
        assert!(sb.capabilities(None).vpn_control_api);
        let old_sb = sb.capabilities(Some(&semver::Version::new(1, 13, 9)));
        assert!(!old_sb.openvpn);
        assert!(!old_sb.openconnect);
        assert!(!old_sb.vpn_control_api);
        let new_sb = sb.capabilities(Some(&semver::Version::new(1, 14, 0)));
        assert!(new_sb.openvpn);
        assert!(new_sb.openconnect);
        assert!(new_sb.vpn_control_api);
        assert!(new_sb.clash_api);
        assert!(new_sb.tun_coexists_with_exit_gateway);
        assert!(!new_sb.split_mixed_inbound_ports);
    }

    #[test]
    fn has_tun_inbound_uses_each_backends_schema() {
        let sb_cfg = json!({ "inbounds": [{ "type": "tun", "tag": "tun-in" }] });
        let xray_cfg = json!({ "inbounds": [{ "protocol": "tun", "tag": "tun-in" }] });
        assert!(dataplane_for(CoreKind::SingBox).has_tun_inbound(&sb_cfg));
        assert!(!dataplane_for(CoreKind::SingBox).has_tun_inbound(&xray_cfg));
        assert!(dataplane_for(CoreKind::Xray).has_tun_inbound(&xray_cfg));
        assert!(!dataplane_for(CoreKind::Xray).has_tun_inbound(&sb_cfg));
    }

    #[test]
    fn record_selector_default_updates_matching_singbox_selector_only() {
        let mut compiled = CompiledConfig {
            core: CoreKind::SingBox,
            json: json!({
                "outbounds": [
                    { "type": "selector", "tag": "proxy", "outbounds": ["n1", "n2"], "default": "n1" },
                    { "type": "direct", "tag": "direct" }
                ]
            }),
            warnings: Vec::new(),
            inbounds: Vec::new(),
            rule_sets: Vec::new(),
            default_outbound: String::new(),
            default_proxy: CompiledProxySelection::default(),
            managed_groups: Vec::new(),
            core_version: None,
            vpn_api: None,
        };
        let sb = dataplane_for(CoreKind::SingBox);
        assert!(sb.has_persisted_selectors(&compiled));
        assert!(sb.record_selector_default(&mut compiled, "proxy", "n2"));
        assert_eq!(compiled.json["outbounds"][0]["default"], "n2");
        assert!(!sb.record_selector_default(&mut compiled, "proxy", "missing"));
        assert!(!dataplane_for(CoreKind::Xray).record_selector_default(
            &mut compiled,
            "proxy",
            "n1"
        ));
    }

    #[tokio::test]
    async fn apply_and_xray_select_return_restart() {
        let compiled = CompiledConfig {
            core: CoreKind::Xray,
            json: json!({}),
            warnings: Vec::new(),
            inbounds: Vec::new(),
            rule_sets: Vec::new(),
            default_outbound: String::new(),
            default_proxy: CompiledProxySelection::default(),
            managed_groups: Vec::new(),
            core_version: None,
            vpn_api: None,
        };
        let xray = dataplane_for(CoreKind::Xray);
        let mut running = xray.start(&compiled).await.unwrap();
        assert_eq!(
            xray.apply(running.as_mut(), &compiled).await.unwrap(),
            ApplyMode::Restart
        );
        assert_eq!(
            xray.select(running.as_ref(), "proxy", "n1").await.unwrap(),
            ApplyMode::Restart
        );

        let sb = dataplane_for(CoreKind::SingBox);
        let mut sb_running = sb.start(&compiled).await.unwrap();
        assert_eq!(
            sb.apply(sb_running.as_mut(), &compiled).await.unwrap(),
            ApplyMode::Restart
        );
    }
}
