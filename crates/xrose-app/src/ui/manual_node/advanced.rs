//! Extended protocol, transport, and anti-censorship inputs for manual node editing.

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::component::{Icon, IconName};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use xrose_core::model::{MultiplexProtocol, NodeDraft, Protocol, TransportKind, XhttpMode};
use xrose_core::settings::Language;

use super::controls::{Presets, fixed_choice, preset_field, secret_field};
use super::{
    AppView, ChoiceGroup, FieldWidth, Palette, dialog_control_row, dialog_field,
    dialog_field_with_desc, dialog_section_heading, divider, pill, textarea_field, toggle,
};
use crate::i18n::tr;

pub(crate) struct AdvancedNodeForm {
    pub open: bool,

    // Protocol extras
    pub alter_id: Entity<InputState>,
    pub vless_encryption: Entity<InputState>,
    pub plugin: Entity<InputState>,
    pub plugin_opts: Entity<InputState>,
    pub udp_over_tcp: bool,

    pub obfs: String,
    pub hy1_obfs: Entity<InputState>,
    pub obfs_password: Entity<InputState>,
    pub server_ports: Entity<InputState>,
    pub hop_interval_secs: Entity<InputState>,
    pub up_mbps: Entity<InputState>,
    pub down_mbps: Entity<InputState>,

    pub congestion_control: String,
    pub udp_relay_mode: String,

    pub anytls_idle_check: Entity<InputState>,
    pub anytls_idle_timeout: Entity<InputState>,
    pub anytls_min_idle: Entity<InputState>,

    pub shadowtls_inner_protocol: String,
    pub shadowtls_inner_method: Entity<InputState>,
    pub shadowtls_inner_password: Entity<InputState>,
    pub shadowtls_inner_uuid: Entity<InputState>,

    pub naive_quic: bool,
    pub naive_congestion_control: String,
    pub naive_insecure_concurrency: Entity<InputState>,
    pub naive_extra_headers: Entity<TextareaState>,

    pub ssh_private_key: Entity<TextareaState>,
    pub ssh_private_key_passphrase: Entity<InputState>,
    pub ssh_host_key: Entity<TextareaState>,
    pub ssh_host_key_algorithms: Entity<InputState>,
    pub ssh_client_version: Entity<InputState>,

    pub snell_version: u8,
    pub snell_obfs_mode: String,
    pub snell_obfs_host: Entity<InputState>,
    pub snell_mode: String,

    pub masque_path: Entity<InputState>,
    pub masque_version: String,
    pub masque_disable_version_fallback: bool,
    pub masque_mtu: Entity<InputState>,
    pub masque_headers: Entity<TextareaState>,

    // Reality & Transport extras
    pub reality_spider_x: Entity<InputState>,
    pub reality_mldsa65_verify: Entity<InputState>,
    pub ws_max_early_data: Entity<InputState>,
    pub ws_early_data_header: Entity<InputState>,
    pub xhttp_mode: XhttpMode,

    pub kcp_header_type: Entity<InputState>,
    pub kcp_header_domain: Entity<InputState>,
    pub kcp_seed: Entity<InputState>,
    pub kcp_mtu: Entity<InputState>,
    pub kcp_tti: Entity<InputState>,
    pub kcp_uplink_capacity: Entity<InputState>,
    pub kcp_downlink_capacity: Entity<InputState>,
    pub kcp_congestion: bool,

    // Collapsible Advanced Transport & Anti-censorship
    pub mux_enabled: bool,
    pub mux_protocol: MultiplexProtocol,
    pub mux_max_connections: Entity<InputState>,
    pub mux_min_streams: Entity<InputState>,
    pub mux_max_streams: Entity<InputState>,
    pub mux_padding: bool,
    pub mux_brutal_up_mbps: Entity<InputState>,
    pub mux_brutal_down_mbps: Entity<InputState>,
    pub mux_xudp_concurrency: Entity<InputState>,

    pub tls_ech_config: Entity<TextareaState>,
    pub tls_cert_sha256: Entity<InputState>,
    pub tls_ca_pem: Entity<TextareaState>,

    pub fragment_enabled: bool,
    pub fragment_packets: Entity<InputState>,
    pub fragment_length: Entity<InputState>,
    pub fragment_interval_ms: Entity<InputState>,
    pub fragment_record: bool,
    pub fragment_udp_noise: bool,
}

impl AdvancedNodeForm {
    pub fn new(window: &mut Window, cx: &mut Context<AppView>) -> Self {
        let text = |window: &mut Window, cx: &mut Context<AppView>, placeholder: &str| {
            let p = placeholder.to_string();
            cx.new(|cx| InputState::new(window, cx).placeholder(p))
        };
        let masked = |window: &mut Window, cx: &mut Context<AppView>| {
            cx.new(|cx| InputState::new(window, cx).masked(true))
        };
        let digits = |window: &mut Window, cx: &mut Context<AppView>, placeholder: &str| {
            let p = placeholder.to_string();
            cx.new(|cx| {
                InputState::new(window, cx)
                    .validate(|text, _| text.bytes().all(|b| b.is_ascii_digit()))
                    .placeholder(p)
            })
        };
        let area = |window: &mut Window, cx: &mut Context<AppView>| {
            cx.new(|cx| TextareaState::new(window, cx).rows(3))
        };
        Self {
            open: false,
            alter_id: digits(window, cx, "0"),
            vless_encryption: text(window, cx, "none 或 mlkem768..."),
            plugin: text(window, cx, "obfs-local / v2ray-plugin"),
            plugin_opts: text(window, cx, "obfs=http;obfs-host=example.com"),
            udp_over_tcp: false,
            obfs: String::new(),
            hy1_obfs: masked(window, cx),
            obfs_password: masked(window, cx),
            server_ports: text(window, cx, "20000:30000, 40000"),
            hop_interval_secs: digits(window, cx, "30"),
            up_mbps: digits(window, cx, "50"),
            down_mbps: digits(window, cx, "200"),
            congestion_control: "bbr".into(),
            udp_relay_mode: "native".into(),
            anytls_idle_check: text(window, cx, "30s"),
            anytls_idle_timeout: text(window, cx, "30s"),
            anytls_min_idle: digits(window, cx, "5"),
            shadowtls_inner_protocol: String::new(),
            shadowtls_inner_method: text(window, cx, "2022-blake3-aes-128-gcm"),
            shadowtls_inner_password: masked(window, cx),
            shadowtls_inner_uuid: text(window, cx, "xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx"),
            naive_quic: false,
            naive_congestion_control: String::new(),
            naive_insecure_concurrency: digits(window, cx, "2"),
            naive_extra_headers: area(window, cx),
            ssh_private_key: area(window, cx),
            ssh_private_key_passphrase: masked(window, cx),
            ssh_host_key: area(window, cx),
            ssh_host_key_algorithms: text(window, cx, "ssh-ed25519, rsa-sha2-512"),
            ssh_client_version: text(window, cx, "SSH-2.0-OpenSSH_9.6"),
            snell_version: 4,
            snell_obfs_mode: String::new(),
            snell_obfs_host: text(window, cx, "example.com"),
            snell_mode: "default".into(),
            masque_path: text(window, cx, "/.well-known/masque/udp/"),
            masque_version: String::new(),
            masque_disable_version_fallback: false,
            masque_mtu: digits(window, cx, "1280"),
            masque_headers: area(window, cx),
            reality_spider_x: text(window, cx, "/"),
            reality_mldsa65_verify: text(window, cx, "Base64url 公钥"),
            ws_max_early_data: digits(window, cx, "2048"),
            ws_early_data_header: text(window, cx, "Sec-WebSocket-Protocol"),
            xhttp_mode: XhttpMode::Auto,
            kcp_header_type: text(window, cx, "none"),
            kcp_header_domain: text(window, cx, "example.com"),
            kcp_seed: text(window, cx, "可选混淆密钥"),
            kcp_mtu: digits(window, cx, "1350"),
            kcp_tti: digits(window, cx, "50"),
            kcp_uplink_capacity: digits(window, cx, "5"),
            kcp_downlink_capacity: digits(window, cx, "20"),
            kcp_congestion: false,
            mux_enabled: false,
            mux_protocol: MultiplexProtocol::default(),
            mux_max_connections: digits(window, cx, "4"),
            mux_min_streams: digits(window, cx, "4"),
            mux_max_streams: digits(window, cx, "0"),
            mux_padding: false,
            mux_brutal_up_mbps: digits(window, cx, "0"),
            mux_brutal_down_mbps: digits(window, cx, "0"),
            mux_xudp_concurrency: digits(window, cx, "16"),
            tls_ech_config: area(window, cx),
            tls_cert_sha256: text(window, cx, "64 位 Hex 或 Base64，逗号分隔"),
            tls_ca_pem: area(window, cx),
            fragment_enabled: false,
            fragment_packets: text(window, cx, "tlshello"),
            fragment_length: text(window, cx, "100-200"),
            fragment_interval_ms: text(window, cx, "10-20"),
            fragment_record: false,
            fragment_udp_noise: false,
        }
    }

    pub fn localize_inputs(&self, lang: Language, window: &mut Window, cx: &mut Context<AppView>) {
        let t = |zh: &'static str, en: &'static str| tr(lang, zh, en);
        for (input, placeholder) in [
            (
                &self.vless_encryption,
                t(
                    "留空或 none，支持 Xray mlkem768...",
                    "Blank or none; supports Xray mlkem768...",
                ),
            ),
            (
                &self.plugin_opts,
                t(
                    "obfs=http;obfs-host=example.com",
                    "obfs=http;obfs-host=example.com",
                ),
            ),
            (
                &self.hy1_obfs,
                t("XPlus 混淆密码（可选）", "XPlus obfs password (optional)"),
            ),
            (
                &self.obfs_password,
                t("Salamander 密码", "Salamander password"),
            ),
            (
                &self.shadowtls_inner_password,
                t("内层代理密码", "Inner proxy password"),
            ),
            (
                &self.ssh_private_key_passphrase,
                t("私钥密码（可选）", "Key passphrase (optional)"),
            ),
            (&self.kcp_seed, t("可选混淆密钥", "Optional seed")),
            (
                &self.tls_cert_sha256,
                t(
                    "64 位 SHA256 Hex 或 Base64，逗号分隔",
                    "SHA256 hex or Base64 pins, comma-separated",
                ),
            ),
            (
                &self.reality_mldsa65_verify,
                t(
                    "ML-DSA-65 验证密钥（可选）",
                    "ML-DSA-65 verify key (optional)",
                ),
            ),
        ] {
            input.update(cx, |s, cx| s.set_placeholder(placeholder, window, cx));
        }
    }

    pub fn load(&mut self, draft: &NodeDraft, window: &mut Window, cx: &mut Context<AppView>) {
        // Collapsible evasion drawer starts collapsed by default on every open/reset.
        self.open = false;
        for input in [
            &self.hy1_obfs,
            &self.obfs_password,
            &self.shadowtls_inner_password,
            &self.ssh_private_key_passphrase,
        ] {
            input.update(cx, |s, cx| s.set_masked(true, window, cx));
        }
        self.udp_over_tcp = draft.udp_over_tcp;
        self.obfs = if draft.protocol == Protocol::Hysteria2 {
            draft.obfs.clone()
        } else {
            String::new()
        };
        let hy1_obfs = if draft.protocol == Protocol::Hysteria {
            draft.obfs.clone()
        } else {
            String::new()
        };
        self.congestion_control = if draft.congestion_control.is_empty() {
            "bbr".into()
        } else {
            draft.congestion_control.clone()
        };
        self.udp_relay_mode = if draft.udp_relay_mode.is_empty() {
            "native".into()
        } else {
            draft.udp_relay_mode.clone()
        };
        self.shadowtls_inner_protocol = draft.shadowtls_inner_protocol.clone();
        self.naive_quic = draft.naive_quic;
        self.naive_congestion_control = draft.naive_congestion_control.clone();
        self.snell_version = if matches!(draft.snell_version, 4 | 6) {
            draft.snell_version
        } else {
            4
        };
        self.snell_obfs_mode = draft.snell_obfs_mode.clone();
        self.snell_mode = if draft.snell_mode.is_empty() {
            "default".into()
        } else {
            draft.snell_mode.clone()
        };
        self.masque_version = draft.masque_version.clone();
        self.masque_disable_version_fallback = draft.masque_disable_version_fallback;
        self.xhttp_mode = draft.xhttp_mode;
        self.kcp_congestion = draft.kcp_congestion;
        self.mux_enabled = draft.mux_enabled;
        self.mux_protocol = draft.mux_protocol;
        self.mux_padding = draft.mux_padding;
        self.fragment_enabled = draft.fragment_enabled;
        self.fragment_record = draft.fragment_record;
        self.fragment_udp_noise = draft.fragment_udp_noise;

        let inputs: [(&Entity<InputState>, String); 33] = [
            (&self.alter_id, draft.alter_id.clone()),
            (&self.vless_encryption, draft.vless_encryption.clone()),
            (&self.plugin, draft.plugin.clone()),
            (&self.plugin_opts, draft.plugin_opts.clone()),
            (&self.hy1_obfs, hy1_obfs),
            (&self.obfs_password, draft.obfs_password.clone()),
            (&self.server_ports, draft.server_ports.clone()),
            (&self.hop_interval_secs, draft.hop_interval_secs.clone()),
            (&self.up_mbps, draft.up_mbps.clone()),
            (&self.down_mbps, draft.down_mbps.clone()),
            (&self.anytls_idle_check, draft.anytls_idle_check.clone()),
            (&self.anytls_idle_timeout, draft.anytls_idle_timeout.clone()),
            (&self.anytls_min_idle, draft.anytls_min_idle.clone()),
            (
                &self.shadowtls_inner_method,
                draft.shadowtls_inner_method.clone(),
            ),
            (
                &self.shadowtls_inner_password,
                draft.shadowtls_inner_password.clone(),
            ),
            (
                &self.shadowtls_inner_uuid,
                draft.shadowtls_inner_uuid.clone(),
            ),
            (
                &self.naive_insecure_concurrency,
                draft.naive_insecure_concurrency.clone(),
            ),
            (
                &self.ssh_private_key_passphrase,
                draft.ssh_private_key_passphrase.clone(),
            ),
            (
                &self.ssh_host_key_algorithms,
                draft.ssh_host_key_algorithms.clone(),
            ),
            (&self.ssh_client_version, draft.ssh_client_version.clone()),
            (&self.snell_obfs_host, draft.snell_obfs_host.clone()),
            (&self.masque_path, draft.masque_path.clone()),
            (&self.masque_mtu, draft.masque_mtu.clone()),
            (&self.reality_spider_x, draft.reality_spider_x.clone()),
            (
                &self.reality_mldsa65_verify,
                draft.reality_mldsa65_verify.clone(),
            ),
            (&self.ws_max_early_data, draft.ws_max_early_data.clone()),
            (
                &self.ws_early_data_header,
                draft.ws_early_data_header.clone(),
            ),
            (&self.kcp_header_type, draft.kcp_header_type.clone()),
            (&self.kcp_header_domain, draft.kcp_header_domain.clone()),
            (&self.kcp_seed, draft.kcp_seed.clone()),
            (&self.kcp_mtu, draft.kcp_mtu.clone()),
            (&self.kcp_tti, draft.kcp_tti.clone()),
            (&self.tls_cert_sha256, draft.tls_cert_sha256.clone()),
        ];
        for (input, value) in inputs {
            let window = &mut *window;
            let cx = &mut *cx;
            input.update(cx, |s, cx| s.set_value(value, window, cx));
        }
        let extra_inputs: [(&Entity<InputState>, &str); 10] = [
            (&self.kcp_uplink_capacity, &draft.kcp_uplink_capacity),
            (&self.kcp_downlink_capacity, &draft.kcp_downlink_capacity),
            (&self.mux_max_connections, &draft.mux_max_connections),
            (&self.mux_min_streams, &draft.mux_min_streams),
            (&self.mux_max_streams, &draft.mux_max_streams),
            (&self.mux_brutal_up_mbps, &draft.mux_brutal_up_mbps),
            (&self.mux_brutal_down_mbps, &draft.mux_brutal_down_mbps),
            (&self.mux_xudp_concurrency, &draft.mux_xudp_concurrency),
            (&self.fragment_packets, &draft.fragment_packets),
            (&self.fragment_length, &draft.fragment_length),
        ];
        for (input, value) in extra_inputs {
            let value = value.to_string();
            let window = &mut *window;
            let cx = &mut *cx;
            input.update(cx, |s, cx| s.set_value(value, window, cx));
        }
        self.fragment_interval_ms.update(cx, |s, cx| {
            s.set_value(draft.fragment_interval_ms.clone(), window, cx)
        });
        for (area, value) in [
            (&self.naive_extra_headers, &draft.naive_extra_headers),
            (&self.ssh_private_key, &draft.ssh_private_key),
            (&self.ssh_host_key, &draft.ssh_host_key),
            (&self.masque_headers, &draft.masque_headers),
            (&self.tls_ech_config, &draft.tls_ech_config),
            (&self.tls_ca_pem, &draft.tls_ca_pem),
        ] {
            let value = value.clone();
            let window = &mut *window;
            let cx = &mut *cx;
            area.update(cx, |s, cx| s.set_value(value, window, cx));
        }
    }

    pub fn write(&self, protocol: Protocol, draft: &mut NodeDraft, cx: &App) {
        let read = |e: &Entity<InputState>| e.read(cx).value().to_string();
        let read_area = |e: &Entity<TextareaState>| e.read(cx).value().to_string();

        draft.alter_id = read(&self.alter_id);
        draft.vless_encryption = read(&self.vless_encryption);
        draft.plugin = read(&self.plugin);
        draft.plugin_opts = read(&self.plugin_opts);
        draft.udp_over_tcp = self.udp_over_tcp;
        draft.obfs = if protocol == Protocol::Hysteria {
            read(&self.hy1_obfs)
        } else {
            self.obfs.clone()
        };
        draft.obfs_password = read(&self.obfs_password);
        draft.server_ports = read(&self.server_ports);
        draft.hop_interval_secs = read(&self.hop_interval_secs);
        draft.up_mbps = read(&self.up_mbps);
        draft.down_mbps = read(&self.down_mbps);
        draft.congestion_control = self.congestion_control.clone();
        draft.udp_relay_mode = self.udp_relay_mode.clone();
        draft.anytls_idle_check = read(&self.anytls_idle_check);
        draft.anytls_idle_timeout = read(&self.anytls_idle_timeout);
        draft.anytls_min_idle = read(&self.anytls_min_idle);
        draft.shadowtls_inner_protocol = self.shadowtls_inner_protocol.clone();
        draft.shadowtls_inner_method = read(&self.shadowtls_inner_method);
        draft.shadowtls_inner_password = read(&self.shadowtls_inner_password);
        draft.shadowtls_inner_uuid = read(&self.shadowtls_inner_uuid);
        draft.naive_quic = self.naive_quic;
        draft.naive_congestion_control = self.naive_congestion_control.clone();
        draft.naive_insecure_concurrency = read(&self.naive_insecure_concurrency);
        draft.naive_extra_headers = read_area(&self.naive_extra_headers);
        draft.ssh_private_key = read_area(&self.ssh_private_key);
        draft.ssh_private_key_passphrase = read(&self.ssh_private_key_passphrase);
        draft.ssh_host_key = read_area(&self.ssh_host_key);
        draft.ssh_host_key_algorithms = read(&self.ssh_host_key_algorithms);
        draft.ssh_client_version = read(&self.ssh_client_version);
        draft.snell_version = self.snell_version;
        draft.snell_obfs_mode = self.snell_obfs_mode.clone();
        draft.snell_obfs_host = read(&self.snell_obfs_host);
        draft.snell_mode = self.snell_mode.clone();
        draft.masque_path = read(&self.masque_path);
        draft.masque_version = self.masque_version.clone();
        draft.masque_disable_version_fallback = self.masque_disable_version_fallback;
        draft.masque_mtu = read(&self.masque_mtu);
        draft.masque_headers = read_area(&self.masque_headers);

        draft.reality_spider_x = read(&self.reality_spider_x);
        draft.reality_mldsa65_verify = read(&self.reality_mldsa65_verify);
        draft.ws_max_early_data = read(&self.ws_max_early_data);
        draft.ws_early_data_header = read(&self.ws_early_data_header);
        draft.xhttp_mode = self.xhttp_mode;
        draft.kcp_header_type = read(&self.kcp_header_type);
        draft.kcp_header_domain = read(&self.kcp_header_domain);
        draft.kcp_seed = read(&self.kcp_seed);
        draft.kcp_mtu = read(&self.kcp_mtu);
        draft.kcp_tti = read(&self.kcp_tti);
        draft.kcp_uplink_capacity = read(&self.kcp_uplink_capacity);
        draft.kcp_downlink_capacity = read(&self.kcp_downlink_capacity);
        draft.kcp_congestion = self.kcp_congestion;

        draft.mux_enabled = self.mux_enabled;
        draft.mux_protocol = self.mux_protocol;
        draft.mux_max_connections = read(&self.mux_max_connections);
        draft.mux_min_streams = read(&self.mux_min_streams);
        draft.mux_max_streams = read(&self.mux_max_streams);
        draft.mux_padding = self.mux_padding;
        draft.mux_brutal_up_mbps = read(&self.mux_brutal_up_mbps);
        draft.mux_brutal_down_mbps = read(&self.mux_brutal_down_mbps);
        draft.mux_xudp_concurrency = read(&self.mux_xudp_concurrency);

        draft.tls_ech_config = read_area(&self.tls_ech_config);
        draft.tls_cert_sha256 = read(&self.tls_cert_sha256);
        draft.tls_ca_pem = read_area(&self.tls_ca_pem);

        draft.fragment_enabled = self.fragment_enabled;
        draft.fragment_packets = read(&self.fragment_packets);
        draft.fragment_length = read(&self.fragment_length);
        draft.fragment_interval_ms = read(&self.fragment_interval_ms);
        draft.fragment_record = self.fragment_record;
        draft.fragment_udp_noise = self.fragment_udp_noise;
    }

    pub fn active_count(&self, cx: &App) -> usize {
        let has_area = |e: &Entity<TextareaState>| !e.read(cx).value().trim().is_empty();
        let has_input = |e: &Entity<InputState>| !e.read(cx).value().trim().is_empty();
        usize::from(self.mux_enabled)
            + usize::from(has_area(&self.tls_ech_config))
            + usize::from(has_input(&self.tls_cert_sha256))
            + usize::from(has_area(&self.tls_ca_pem))
            + usize::from(self.fragment_enabled || self.fragment_record)
            + usize::from(self.fragment_udp_noise)
    }

    pub fn protocol_extra_fields(
        &self,
        protocol: Protocol,
        p: &Palette,
        lang: Language,
        cx: &Context<AppView>,
    ) -> Vec<Div> {
        let t = |zh: &'static str, en: &'static str| tr(lang, zh, en);
        let mut rows = Vec::new();
        match protocol {
            Protocol::Vmess => {
                rows.push(dialog_field(
                    p,
                    "AlterID",
                    &self.alter_id,
                    FieldWidth::Compact,
                ));
            }
            Protocol::Vless => {
                rows.push(dialog_field(
                    p,
                    t("VLESS Encryption（可选）", "VLESS Encryption (optional)"),
                    &self.vless_encryption,
                    FieldWidth::Full,
                ));
            }
            Protocol::Shadowsocks => {
                rows.push(dialog_field(
                    p,
                    t("插件（可选）", "Plugin (optional)"),
                    &self.plugin,
                    FieldWidth::Medium,
                ));
                rows.push(dialog_field(
                    p,
                    t("插件参数（可选）", "Plugin options (optional)"),
                    &self.plugin_opts,
                    FieldWidth::Full,
                ));
                rows.push(dialog_control_row(
                    p,
                    "UDP over TCP",
                    "",
                    toggle(
                        "mn-ss-uot",
                        t("启用 UDP over TCP", "Enable UoT"),
                        self.udp_over_tcp,
                    )
                    .on_change(cx.listener(|this, checked, _, cx| {
                        this.manual_form.adv.udp_over_tcp = *checked;
                        cx.notify();
                    })),
                ));
            }
            Protocol::Hysteria2 => {
                rows.push(dialog_control_row(
                    p,
                    t("混淆（可选）", "Obfs (optional)"),
                    "",
                    fixed_choice(
                        "mn-hy2-obfs",
                        &["", "salamander"],
                        &self.obfs,
                        t("关闭", "None"),
                        cx,
                        |this, value| {
                            this.manual_form.adv.obfs = value.into();
                        },
                    ),
                ));
                if self.obfs == "salamander" || !self.obfs_password.read(cx).value().is_empty() {
                    rows.push(secret_field(
                        p,
                        t("混淆密码", "Obfs password"),
                        &self.obfs_password,
                    ));
                }
                rows.extend([
                    dialog_field(
                        p,
                        t("跳跃端口（可选）", "Hop ports (optional)"),
                        &self.server_ports,
                        FieldWidth::Full,
                    ),
                    dialog_field(
                        p,
                        t("跳跃间隔（秒）", "Hop interval (s)"),
                        &self.hop_interval_secs,
                        FieldWidth::Compact,
                    ),
                    dialog_field(
                        p,
                        t("上行带宽（Mbps）", "Upload (Mbps)"),
                        &self.up_mbps,
                        FieldWidth::Compact,
                    ),
                    dialog_field(
                        p,
                        t("下行带宽（Mbps）", "Download (Mbps)"),
                        &self.down_mbps,
                        FieldWidth::Compact,
                    ),
                ]);
            }
            Protocol::Hysteria => {
                rows.extend([
                    secret_field(
                        p,
                        t("XPlus 混淆密码（可选）", "XPlus obfs key (optional)"),
                        &self.hy1_obfs,
                    ),
                    dialog_field(
                        p,
                        t("跳跃端口（可选）", "Hop ports (optional)"),
                        &self.server_ports,
                        FieldWidth::Full,
                    ),
                    dialog_field(
                        p,
                        t("跳跃间隔（秒）", "Hop interval (s)"),
                        &self.hop_interval_secs,
                        FieldWidth::Compact,
                    ),
                    dialog_field(
                        p,
                        t("上行带宽（Mbps）", "Upload (Mbps)"),
                        &self.up_mbps,
                        FieldWidth::Compact,
                    ),
                    dialog_field(
                        p,
                        t("下行带宽（Mbps）", "Download (Mbps)"),
                        &self.down_mbps,
                        FieldWidth::Compact,
                    ),
                ]);
            }
            Protocol::Tuic => {
                rows.push(dialog_control_row(
                    p,
                    t("拥塞控制", "Congestion control"),
                    "",
                    fixed_choice(
                        "mn-tuic-cc",
                        &["bbr", "cubic", "new_reno"],
                        &self.congestion_control,
                        "bbr".into(),
                        cx,
                        |this, value| {
                            this.manual_form.adv.congestion_control = value.into();
                        },
                    ),
                ));
                rows.push(dialog_control_row(
                    p,
                    t("UDP 中继模式", "UDP relay mode"),
                    "",
                    fixed_choice(
                        "mn-tuic-udp-relay",
                        &["native", "quic"],
                        &self.udp_relay_mode,
                        "native".into(),
                        cx,
                        |this, value| {
                            this.manual_form.adv.udp_relay_mode = value.into();
                        },
                    ),
                ));
            }
            Protocol::Anytls => {
                rows.extend([
                    dialog_field(
                        p,
                        t("空闲检测间隔", "Idle check interval"),
                        &self.anytls_idle_check,
                        FieldWidth::Compact,
                    ),
                    dialog_field(
                        p,
                        t("空闲会话超时", "Idle session timeout"),
                        &self.anytls_idle_timeout,
                        FieldWidth::Compact,
                    ),
                    dialog_field(
                        p,
                        t("最小空闲会话数", "Min idle sessions"),
                        &self.anytls_min_idle,
                        FieldWidth::Compact,
                    ),
                ]);
            }
            Protocol::Shadowtls => {
                let inner_opts = ["", "ss", "vmess"];
                let selected = inner_opts
                    .iter()
                    .position(|v| *v == self.shadowtls_inner_protocol.as_str())
                    .or(Some(0));
                rows.push(dialog_control_row(
                    p,
                    t("内层代理协议", "Inner protocol"),
                    t(
                        "可内嵌 Shadowsocks / VMess，或留空仅作链跳点。",
                        "Embed Shadowsocks / VMess or keep empty for proxy chains.",
                    ),
                    ChoiceGroup::new(
                        "mn-stls-inner",
                        vec![
                            t("仅握手", "Handshake only"),
                            "Shadowsocks".into(),
                            "VMess".into(),
                        ],
                        selected,
                    )
                    .small()
                    .on_change(cx.listener(move |this, idx: &usize, _, cx| {
                        if let Some(&val) = inner_opts.get(*idx) {
                            this.manual_form.adv.shadowtls_inner_protocol = val.into();
                            cx.notify();
                        }
                    })),
                ));
                if self.shadowtls_inner_protocol == "ss" {
                    rows.push(preset_field(
                        p,
                        lang,
                        t("内层加密方式", "Inner cipher"),
                        &self.shadowtls_inner_method,
                        Presets::Single(&[
                            "2022-blake3-aes-128-gcm",
                            "2022-blake3-aes-256-gcm",
                            "aes-256-gcm",
                            "aes-128-gcm",
                            "chacha20-ietf-poly1305",
                        ]),
                    ));
                    rows.push(secret_field(
                        p,
                        t("内层密码", "Inner password"),
                        &self.shadowtls_inner_password,
                    ));
                    rows.push(dialog_control_row(
                        p,
                        "UDP over TCP",
                        "",
                        toggle(
                            "mn-stls-uot",
                            t("启用 UDP over TCP", "Enable UoT"),
                            self.udp_over_tcp,
                        )
                        .on_change(cx.listener(|this, checked, _, cx| {
                            this.manual_form.adv.udp_over_tcp = *checked;
                            cx.notify();
                        })),
                    ));
                } else if self.shadowtls_inner_protocol == "vmess" {
                    rows.push(dialog_field(
                        p,
                        t("内层 VMess UUID", "Inner VMess UUID"),
                        &self.shadowtls_inner_uuid,
                        FieldWidth::Full,
                    ));
                    rows.push(preset_field(
                        p,
                        lang,
                        t("内层加密方式", "Inner security"),
                        &self.shadowtls_inner_method,
                        Presets::Single(&["auto", "aes-128-gcm", "chacha20-poly1305", "none"]),
                    ));
                }
            }
            Protocol::Naive => {
                rows.push(dialog_control_row(
                    p,
                    "QUIC",
                    t("启用 HTTP/3 QUIC 传输", "Use HTTP/3 QUIC transport"),
                    toggle(
                        "mn-naive-quic",
                        t("启用 QUIC", "Enable QUIC"),
                        self.naive_quic,
                    )
                    .on_change(cx.listener(|this, checked, _, cx| {
                        this.manual_form.adv.naive_quic = *checked;
                        cx.notify();
                    })),
                ));
                if self.naive_quic {
                    rows.push(dialog_control_row(
                        p,
                        t("QUIC 拥塞控制", "QUIC congestion control"),
                        "",
                        fixed_choice(
                            "mn-naive-cc",
                            &["", "bbr", "bbr2", "cubic", "reno"],
                            &self.naive_congestion_control,
                            t("默认", "Default"),
                            cx,
                            |this, val| {
                                this.manual_form.adv.naive_congestion_control = val.into();
                            },
                        ),
                    ));
                }
                rows.push(dialog_field(
                    p,
                    t("并发连接数（可选）", "Concurrency (optional)"),
                    &self.naive_insecure_concurrency,
                    FieldWidth::Compact,
                ));
                rows.push(dialog_control_row(
                    p,
                    "UDP over TCP",
                    "",
                    toggle(
                        "mn-naive-uot",
                        t("启用 UDP over TCP", "Enable UoT"),
                        self.udp_over_tcp,
                    )
                    .on_change(cx.listener(|this, checked, _, cx| {
                        this.manual_form.adv.udp_over_tcp = *checked;
                        cx.notify();
                    })),
                ));
                rows.push(textarea_field(
                    p,
                    t("额外请求头（可选）", "Extra headers (optional)"),
                    t(
                        "每行一条，格式 Header: Value",
                        "One per line: Header: Value",
                    ),
                    &self.naive_extra_headers,
                ));
            }
            Protocol::Ssh => {
                rows.extend([
                    textarea_field(
                        p,
                        t("SSH 私钥（可选）", "SSH private key (optional)"),
                        t(
                            "支持 PEM/OpenSSH 私钥正文，密码与私钥二选一必填",
                            "PEM/OpenSSH private key content (password or key required)",
                        ),
                        &self.ssh_private_key,
                    ),
                    secret_field(
                        p,
                        t("私钥密码（可选）", "Key passphrase (optional)"),
                        &self.ssh_private_key_passphrase,
                    ),
                    textarea_field(
                        p,
                        t("Host Key 公钥（可选）", "Host key (optional)"),
                        t("每行一条主机公钥签名", "One host public key per line"),
                        &self.ssh_host_key,
                    ),
                    dialog_field(
                        p,
                        t("主机密钥算法（可选）", "Host key algorithms"),
                        &self.ssh_host_key_algorithms,
                        FieldWidth::Full,
                    ),
                    dialog_field(
                        p,
                        t("客户端标识（可选）", "Client version (optional)"),
                        &self.ssh_client_version,
                        FieldWidth::Medium,
                    ),
                ]);
            }
            Protocol::Snell => {
                rows.push(dialog_control_row(
                    p,
                    t("协议版本", "Snell version"),
                    "",
                    ChoiceGroup::new(
                        "mn-snell-version",
                        vec!["v4".into(), "v6".into()],
                        if self.snell_version == 6 {
                            Some(1)
                        } else {
                            Some(0)
                        },
                    )
                    .small()
                    .on_change(cx.listener(|this, idx: &usize, _, cx| {
                        this.manual_form.adv.snell_version = if *idx == 1 { 6 } else { 4 };
                        cx.notify();
                    })),
                ));
                if self.snell_version <= 4 {
                    rows.push(dialog_control_row(
                        p,
                        t("混淆模式（v4）", "Obfs mode (v4)"),
                        "",
                        fixed_choice(
                            "mn-snell-obfs",
                            &["", "http", "tls"],
                            &self.snell_obfs_mode,
                            t("关闭", "None"),
                            cx,
                            |this, val| {
                                this.manual_form.adv.snell_obfs_mode = val.into();
                            },
                        ),
                    ));
                    if !self.snell_obfs_mode.is_empty() {
                        rows.push(dialog_field(
                            p,
                            t("混淆域名", "Obfs host"),
                            &self.snell_obfs_host,
                            FieldWidth::Full,
                        ));
                    }
                } else {
                    rows.push(dialog_control_row(
                        p,
                        t("UDP 模式（v6）", "Mode (v6)"),
                        "",
                        fixed_choice(
                            "mn-snell-mode",
                            &["default", "unshaped"],
                            &self.snell_mode,
                            t("默认", "default"),
                            cx,
                            |this, val| {
                                this.manual_form.adv.snell_mode = val.into();
                            },
                        ),
                    ));
                }
            }
            Protocol::Masque => {
                let versions = ["", "1", "2", "3"];
                let selected = versions
                    .iter()
                    .position(|v| *v == self.masque_version.as_str())
                    .or(Some(0));
                rows.extend([
                    dialog_field(
                        p,
                        t("端点路径（可选）", "Path (optional)"),
                        &self.masque_path,
                        FieldWidth::Full,
                    ),
                    dialog_control_row(
                        p,
                        t("HTTP 版本", "HTTP version"),
                        "",
                        ChoiceGroup::new(
                            "mn-masque-ver",
                            vec![
                                t("自动", "Auto"),
                                "HTTP/1".into(),
                                "HTTP/2".into(),
                                "HTTP/3".into(),
                            ],
                            selected,
                        )
                        .small()
                        .on_change(cx.listener(
                            move |this, idx: &usize, _, cx| {
                                if let Some(&v) = versions.get(*idx) {
                                    this.manual_form.adv.masque_version = v.into();
                                    cx.notify();
                                }
                            },
                        )),
                    ),
                    dialog_control_row(
                        p,
                        t("禁止版本回退", "Disable fallback"),
                        "",
                        toggle(
                            "mn-masque-no-fallback",
                            t("仅使用选定 HTTP 版本", "Disable HTTP version fallback"),
                            self.masque_disable_version_fallback,
                        )
                        .on_change(cx.listener(|this, checked, _, cx| {
                            this.manual_form.adv.masque_disable_version_fallback = *checked;
                            cx.notify();
                        })),
                    ),
                    dialog_field(p, "MTU", &self.masque_mtu, FieldWidth::Compact),
                    textarea_field(
                        p,
                        t("自定义请求头（可选）", "Custom headers (optional)"),
                        t(
                            "每行一条，格式 Header: Value",
                            "One per line: Header: Value",
                        ),
                        &self.masque_headers,
                    ),
                ]);
            }
            Protocol::Socks => {
                rows.push(dialog_control_row(
                    p,
                    "UDP over TCP",
                    "",
                    toggle(
                        "mn-socks-uot",
                        t("启用 UDP over TCP", "Enable UoT"),
                        self.udp_over_tcp,
                    )
                    .on_change(cx.listener(|this, checked, _, cx| {
                        this.manual_form.adv.udp_over_tcp = *checked;
                        cx.notify();
                    })),
                ));
            }
            _ => {}
        }
        rows
    }

    pub fn transport_extra_fields(
        &self,
        transport: TransportKind,
        p: &Palette,
        lang: Language,
        cx: &Context<AppView>,
    ) -> Option<Div> {
        let t = |zh: &'static str, en: &'static str| tr(lang, zh, en);
        match transport {
            TransportKind::WebSocket => Some(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(dialog_field_with_desc(
                        p,
                        t("Early Data (ED)", "Early Data (ED)"),
                        t(
                            "可选 0-RTT 早期数据上限（字节），如 2048。",
                            "Optional max early data in bytes, e.g. 2048.",
                        ),
                        &self.ws_max_early_data,
                        FieldWidth::Compact,
                    ))
                    .child(dialog_field(
                        p,
                        t("ED 请求头名", "ED header name"),
                        &self.ws_early_data_header,
                        FieldWidth::Full,
                    )),
            ),
            TransportKind::Xhttp => {
                let modes = [
                    XhttpMode::Auto,
                    XhttpMode::PacketUp,
                    XhttpMode::StreamUp,
                    XhttpMode::StreamOne,
                ];
                let selected = modes.iter().position(|m| *m == self.xhttp_mode);
                Some(dialog_control_row(
                    p,
                    t("XHTTP 模式", "XHTTP mode"),
                    "",
                    ChoiceGroup::new(
                        "mn-xhttp-mode",
                        modes.iter().map(|m| m.as_str().into()).collect(),
                        selected,
                    )
                    .small()
                    .on_change(cx.listener(move |this, idx: &usize, _, cx| {
                        if let Some(&mode) = modes.get(*idx) {
                            this.manual_form.adv.xhttp_mode = mode;
                            cx.notify();
                        }
                    })),
                ))
            }
            TransportKind::Kcp => Some(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(preset_field(
                        p,
                        lang,
                        t("mKCP 伪装类型", "Header type"),
                        &self.kcp_header_type,
                        Presets::Single(&[
                            "none",
                            "srtp",
                            "utp",
                            "wechat-video",
                            "dtls",
                            "wireguard",
                            "dns",
                        ]),
                    ))
                    .child(dialog_field(
                        p,
                        t("伪装域名（可选）", "Header domain (optional)"),
                        &self.kcp_header_domain,
                        FieldWidth::Full,
                    ))
                    .child(dialog_field(
                        p,
                        t("mKCP 密钥（Seed）", "Seed (optional)"),
                        &self.kcp_seed,
                        FieldWidth::Full,
                    ))
                    .child(dialog_field(p, "MTU", &self.kcp_mtu, FieldWidth::Compact))
                    .child(dialog_field(
                        p,
                        "TTI (ms)",
                        &self.kcp_tti,
                        FieldWidth::Compact,
                    ))
                    .child(dialog_field(
                        p,
                        t("上行容量 (MB/s)", "Uplink capacity"),
                        &self.kcp_uplink_capacity,
                        FieldWidth::Compact,
                    ))
                    .child(dialog_field(
                        p,
                        t("下行容量 (MB/s)", "Downlink capacity"),
                        &self.kcp_downlink_capacity,
                        FieldWidth::Compact,
                    ))
                    .child(dialog_control_row(
                        p,
                        t("拥塞控制", "Congestion control"),
                        "",
                        toggle(
                            "mn-kcp-cc",
                            t("启用 mKCP BBR", "Enable mKCP BBR"),
                            self.kcp_congestion,
                        )
                        .on_change(cx.listener(|this, checked, _, cx| {
                            this.manual_form.adv.kcp_congestion = *checked;
                            cx.notify();
                        })),
                    )),
            ),
            _ => None,
        }
    }

    pub fn collapsible_evasion_section(
        &self,
        protocol: Protocol,
        tls_capable: bool,
        p: &Palette,
        lang: Language,
        cx: &Context<AppView>,
    ) -> Option<Div> {
        if protocol.is_vpn()
            || matches!(
                protocol,
                Protocol::Wireguard | Protocol::Ssh | Protocol::Snell
            )
        {
            return None;
        }
        let t = |zh: &'static str, en: &'static str| tr(lang, zh, en);
        let active_count = self.active_count(cx);
        let header = Button::new("toggle-manual-advanced")
            .ghost()
            .compact()
            .h(px(super::super::theme::CONTROL_HEIGHT))
            .w_full()
            .on_click(cx.listener(|this, _, _, cx| {
                this.manual_form.adv.open = !this.manual_form.adv.open;
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(if self.open {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .size(px(14.))
                                .text_color(p.muted_fg),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.fg)
                                    .child(t(
                                        "高级传输与抗审查",
                                        "Advanced transport & anti-censorship",
                                    )),
                            ),
                    )
                    .when(active_count > 0, |d| {
                        d.child(pill(
                            format!("{active_count} {}", t("项启用", "active")),
                            p.primary,
                            p.accent,
                        ))
                    }),
            );

        let mux_protocols = MultiplexProtocol::all();
        let selected_mux_proto = mux_protocols
            .iter()
            .position(|proto| *proto == self.mux_protocol);

        let section = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(divider(p))
            .child(header)
            .when(self.open, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .pl_2()
                        .child(dialog_section_heading(p, t("多路复用 (Mux)", "Multiplex (Mux)")))
                        .child(dialog_control_row(
                            p,
                            "Multiplex",
                            t(
                                "对 TCP 连接复用底层传输，减少握手开销。",
                                "Multiplex streams over shared connections.",
                            ),
                            toggle("mn-mux-enabled", t("启用 Mux", "Enable Mux"), self.mux_enabled)
                                .on_change(cx.listener(|this, checked, _, cx| {
                                    this.manual_form.adv.mux_enabled = *checked;
                                    cx.notify();
                                })),
                        ))
                        .when(self.mux_enabled, |d| {
                            d.child(dialog_control_row(
                                p,
                                t("复用协议", "Protocol"),
                                "",
                                ChoiceGroup::new(
                                    "mn-mux-proto",
                                    mux_protocols
                                        .iter()
                                        .map(|proto| proto.display_name().into())
                                        .collect(),
                                    selected_mux_proto,
                                )
                                .small()
                                .on_change(cx.listener(move |this, idx: &usize, _, cx| {
                                    if let Some(&proto) = mux_protocols.get(*idx) {
                                        this.manual_form.adv.mux_protocol = proto;
                                        cx.notify();
                                    }
                                })),
                            ))
                            .child(dialog_control_row(
                                p,
                                "Padding",
                                "",
                                toggle(
                                    "mn-mux-padding",
                                    t("启用数据填充", "Enable padding"),
                                    self.mux_padding,
                                )
                                .on_change(cx.listener(|this, checked, _, cx| {
                                    this.manual_form.adv.mux_padding = *checked;
                                    cx.notify();
                                })),
                            ))
                            .child(dialog_field(
                                p,
                                t("最大连接数", "Max connections"),
                                &self.mux_max_connections,
                                FieldWidth::Compact,
                            ))
                            .child(dialog_field(
                                p,
                                t("最小流数量", "Min streams"),
                                &self.mux_min_streams,
                                FieldWidth::Compact,
                            ))
                            .child(dialog_field(
                                p,
                                t("最大流数量", "Max streams"),
                                &self.mux_max_streams,
                                FieldWidth::Compact,
                            ))
                            .child(dialog_field(
                                p,
                                t("Brutal 上行 (Mbps)", "Brutal up (Mbps)"),
                                &self.mux_brutal_up_mbps,
                                FieldWidth::Compact,
                            ))
                            .child(dialog_field(
                                p,
                                t("Brutal 下行 (Mbps)", "Brutal down (Mbps)"),
                                &self.mux_brutal_down_mbps,
                                FieldWidth::Compact,
                            ))
                            .child(dialog_field(
                                p,
                                t("XUDP 并发 (Xray)", "XUDP concurrency"),
                                &self.mux_xudp_concurrency,
                                FieldWidth::Compact,
                            ))
                        })
                        .when(tls_capable, |d| {
                            d.child(divider(p))
                                .child(dialog_section_heading(p, t("TLS 增强 / ECH", "TLS / ECH")))
                                .child(textarea_field(
                                    p,
                                    "ECH Config",
                                    t(
                                        "可填 auto / dns（从 DNS 查询）或 Base64 / PEM 配置。",
                                        "Enter auto/dns to query DNS, or paste Base64/PEM ECHConfig.",
                                    ),
                                    &self.tls_ech_config,
                                ))
                                .child(dialog_field(
                                    p,
                                    t("证书公钥 SHA256 Pin", "Cert SHA256 pin"),
                                    &self.tls_cert_sha256,
                                    FieldWidth::Full,
                                ))
                                .child(textarea_field(
                                    p,
                                    t("自定义 CA 证书 (PEM)", "Custom CA (PEM)"),
                                    t("粘贴自定义根证书 PEM 内容", "Paste custom root CA PEM"),
                                    &self.tls_ca_pem,
                                ))
                        })
                        .child(divider(p))
                        .child(dialog_section_heading(
                            p,
                            t("分片与 UDP 干扰", "Fragment & UDP noise"),
                        ))
                        .child(dialog_control_row(
                            p,
                            t("TLS / TCP 分片", "Fragment"),
                            t(
                                "拆分握手报文以绕过 DPI SNI 检测。",
                                "Split ClientHello packets to evade SNI inspection.",
                            ),
                            toggle(
                                "mn-frag-enabled",
                                t("启用分片", "Enable fragment"),
                                self.fragment_enabled,
                            )
                            .on_change(cx.listener(|this, checked, _, cx| {
                                this.manual_form.adv.fragment_enabled = *checked;
                                cx.notify();
                            })),
                        ))
                        .when(self.fragment_enabled, |d| {
                            d.child(preset_field(
                                p,
                                lang,
                                t("分片目标报文", "Target packets"),
                                &self.fragment_packets,
                                Presets::Single(&["tlshello", "1-3", "1-5"]),
                            ))
                            .child(dialog_field(
                                p,
                                t("分片长度（字节范围）", "Length range"),
                                &self.fragment_length,
                                FieldWidth::Medium,
                            ))
                            .child(dialog_field(
                                p,
                                t("分片间隔 (ms)", "Interval (ms)"),
                                &self.fragment_interval_ms,
                                FieldWidth::Medium,
                            ))
                        })
                        .child(dialog_control_row(
                            p,
                            "TLS Record Fragment",
                            "",
                            toggle(
                                "mn-frag-record",
                                t("分段写入 TLS 记录层", "Split TLS record layer"),
                                self.fragment_record,
                            )
                            .on_change(cx.listener(|this, checked, _, cx| {
                                this.manual_form.adv.fragment_record = *checked;
                                cx.notify();
                            })),
                        ))
                        .child(dialog_control_row(
                            p,
                            t("UDP 干扰 (Xray)", "UDP noise (Xray)"),
                            "",
                            toggle(
                                "mn-frag-udp-noise",
                                t("注入 UDP 干扰包", "Enable UDP noise mask"),
                                self.fragment_udp_noise,
                            )
                            .on_change(cx.listener(|this, checked, _, cx| {
                                this.manual_form.adv.fragment_udp_noise = *checked;
                                cx.notify();
                            })),
                        )),
                )
            });
        Some(section)
    }
}

#[cfg(test)]
pub(crate) fn count_active_advanced_options(draft: &NodeDraft) -> usize {
    usize::from(draft.mux_enabled)
        + usize::from(!draft.tls_ech_config.trim().is_empty())
        + usize::from(!draft.tls_cert_sha256.trim().is_empty())
        + usize::from(!draft.tls_ca_pem.trim().is_empty())
        + usize::from(draft.fragment_enabled || draft.fragment_record)
        + usize::from(draft.fragment_udp_noise)
}
