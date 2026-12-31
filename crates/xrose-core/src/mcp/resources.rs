use std::collections::BTreeMap;

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::error::{McpError, McpResult};
use super::grants::{GrantRecord, McpComponent, McpScope};
use super::sanitize::{
    DetailVisibility, build_redactor, derive_opaque_id, format_rfc3339_utc, mask_server_host,
    redact_value_strings, sanitize_untrusted,
};
use super::{McpEngine, StoredOperation};
use crate::model::{
    ChainHop, DIRECT_VIRTUAL_NODE_ID, Matchers, OutboundGroup, RouteAction, RouteRule,
};
use crate::privacy;
use crate::service::{AppService, ProfileRevisions, UiSnapshot};
use crate::util::now_unix;

const DEFAULT_PAGE_SIZE: usize = 50;
const MAX_PAGE_SIZE: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceTarget {
    Catalog,
    Status,
    Profiles,
    Profile(String),
    ProfileNodes(String),
    ProfileChains(String),
    ProfileGroups(String),
    ProfileRouting(String),
    ProfileRuleSets(String),
    ProfileDns(String),
    ProfileInbounds(String),
    GlobalSettings,
    GlobalSubscriptions,
    GlobalMesh,
    RuntimeMode,
    RuntimeCore,
    RuntimeHelper,
    RuntimeUpdates,
    RuntimeSystemProxy,
    RuntimeMesh,
    RuntimeHealth,
    RuntimeFailedConnections,
    RuntimeConnections,
    RuntimeTraffic,
    RuntimeDiagnostics,
    RuntimeLogs,
    Operations,
    OperationById(String),
}

#[derive(Debug, Clone)]
pub struct ParsedUri {
    pub canonical_uri: String,
    pub target: ResourceTarget,
    pub cursor: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CursorToken {
    grant_id: String,
    uri: String,
    rev: u64,
    limit: usize,
    offset: usize,
}

impl ResourceTarget {
    pub fn required_component(&self) -> Option<McpComponent> {
        match self {
            Self::Catalog => None,
            Self::Status | Self::Profile(_) | Self::RuntimeMode => Some(McpComponent::Status),
            Self::Profiles => Some(McpComponent::Profiles),
            Self::ProfileNodes(_) => Some(McpComponent::Nodes),
            Self::ProfileChains(_) => Some(McpComponent::Chains),
            Self::ProfileGroups(_) => Some(McpComponent::Groups),
            Self::ProfileRouting(_) | Self::ProfileRuleSets(_) => Some(McpComponent::Routing),
            Self::ProfileDns(_) => Some(McpComponent::Dns),
            Self::ProfileInbounds(_) => Some(McpComponent::Inbounds),
            Self::GlobalSettings => Some(McpComponent::Settings),
            Self::GlobalSubscriptions => Some(McpComponent::Subscriptions),
            Self::GlobalMesh | Self::RuntimeMesh => Some(McpComponent::Mesh),
            Self::RuntimeCore
            | Self::RuntimeHelper
            | Self::RuntimeUpdates
            | Self::RuntimeSystemProxy
            | Self::RuntimeHealth
            | Self::RuntimeFailedConnections
            | Self::RuntimeConnections
            | Self::RuntimeTraffic
            | Self::RuntimeDiagnostics
            | Self::RuntimeLogs => Some(McpComponent::Runtime),
            Self::Operations | Self::OperationById(_) => Some(McpComponent::Operations),
        }
    }

    pub fn profile_id(&self) -> Option<&str> {
        match self {
            Self::Profile(id)
            | Self::ProfileNodes(id)
            | Self::ProfileChains(id)
            | Self::ProfileGroups(id)
            | Self::ProfileRouting(id)
            | Self::ProfileRuleSets(id)
            | Self::ProfileDns(id)
            | Self::ProfileInbounds(id) => Some(id.as_str()),
            _ => None,
        }
    }
}

pub fn parse_resource_uri(raw: &str) -> McpResult<ParsedUri> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(McpError::invalid_request("资源 URI 不能为空"));
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|_| McpError::invalid_request(format!("无效的资源 URI：{trimmed}")))?;
    if parsed.scheme() != "xrose" || parsed.host_str() != Some("local") {
        return Err(McpError::invalid_request(format!(
            "仅支持 xrose://local/* 资源 URI：{trimmed}"
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() || parsed.port().is_some() {
        return Err(McpError::invalid_request("资源 URI 不得包含认证或端口"));
    }
    let raw_path = parsed.path();
    let lower_path = raw_path.to_ascii_lowercase();
    if lower_path.contains("..")
        || lower_path.contains("%2f")
        || lower_path.contains("%5c")
        || raw_path.contains('\\')
    {
        return Err(McpError::invalid_request("资源 URI 路径包含非法字符"));
    }
    let path = raw_path.trim_matches('/');
    let mut cursor = None;
    let mut limit = None;
    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "cursor" => cursor = Some(v.into_owned()),
            "limit" => {
                let parsed_limit = v
                    .parse::<usize>()
                    .map_err(|_| McpError::invalid_request("分页参数 limit 必须为正整数"))?;
                if parsed_limit == 0 || parsed_limit > MAX_PAGE_SIZE {
                    return Err(McpError::invalid_request(format!(
                        "分页参数 limit 必须在 1..={MAX_PAGE_SIZE} 之间"
                    )));
                }
                limit = Some(parsed_limit);
            }
            other => {
                return Err(McpError::invalid_request(format!(
                    "不支持的查询参数：{other}"
                )));
            }
        }
    }

    let segments: Vec<&str> = if path.is_empty() {
        Vec::new()
    } else {
        path.split('/').collect()
    };

    let target = match segments.as_slice() {
        ["catalog"] => ResourceTarget::Catalog,
        ["status"] => ResourceTarget::Status,
        ["profiles"] => ResourceTarget::Profiles,
        ["profiles", id] if valid_segment_id(id) => ResourceTarget::Profile((*id).to_string()),
        ["profiles", id, "nodes"] if valid_segment_id(id) => {
            ResourceTarget::ProfileNodes((*id).to_string())
        }
        ["profiles", id, "chains"] if valid_segment_id(id) => {
            ResourceTarget::ProfileChains((*id).to_string())
        }
        ["profiles", id, "groups"] if valid_segment_id(id) => {
            ResourceTarget::ProfileGroups((*id).to_string())
        }
        ["profiles", id, "routing"] if valid_segment_id(id) => {
            ResourceTarget::ProfileRouting((*id).to_string())
        }
        ["profiles", id, "rule_sets"] if valid_segment_id(id) => {
            ResourceTarget::ProfileRuleSets((*id).to_string())
        }
        ["profiles", id, "dns"] if valid_segment_id(id) => {
            ResourceTarget::ProfileDns((*id).to_string())
        }
        ["profiles", id, "inbounds"] if valid_segment_id(id) => {
            ResourceTarget::ProfileInbounds((*id).to_string())
        }
        ["global", "settings"] => ResourceTarget::GlobalSettings,
        ["global", "subscriptions"] => ResourceTarget::GlobalSubscriptions,
        ["global", "mesh"] => ResourceTarget::GlobalMesh,
        ["runtime", "mode"] => ResourceTarget::RuntimeMode,
        ["runtime", "core"] => ResourceTarget::RuntimeCore,
        ["runtime", "helper"] => ResourceTarget::RuntimeHelper,
        ["runtime", "updates"] => ResourceTarget::RuntimeUpdates,
        ["runtime", "system_proxy"] => ResourceTarget::RuntimeSystemProxy,
        ["runtime", "mesh"] => ResourceTarget::RuntimeMesh,
        ["runtime", "health"] => ResourceTarget::RuntimeHealth,
        ["runtime", "failed_connections"] => ResourceTarget::RuntimeFailedConnections,
        ["runtime", "connections"] => ResourceTarget::RuntimeConnections,
        ["runtime", "traffic"] => ResourceTarget::RuntimeTraffic,
        ["runtime", "diagnostics"] => ResourceTarget::RuntimeDiagnostics,
        ["runtime", "logs"] => ResourceTarget::RuntimeLogs,
        ["operations"] => ResourceTarget::Operations,
        ["operations", id] if valid_segment_id(id) => {
            ResourceTarget::OperationById((*id).to_string())
        }
        _ => {
            return Err(McpError::not_found(format!(
                "未知资源路径：xrose://local/{path}"
            )));
        }
    };

    Ok(ParsedUri {
        canonical_uri: format!("xrose://local/{path}"),
        target,
        cursor,
        limit,
    })
}

fn valid_segment_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn catalog_resources_for_grant(grant: &GrantRecord, active_profile_id: Option<&str>) -> Value {
    let profile_sample = active_profile_id.unwrap_or("{profile_id}");
    let all_resources = [
        (
            "xrose://local/catalog",
            McpComponent::Status,
            false,
            "MCP 目录与操作约束",
        ),
        (
            "xrose://local/status",
            McpComponent::Status,
            false,
            "版本、活动配置、模式与运行概览",
        ),
        (
            "xrose://local/profiles",
            McpComponent::Profiles,
            false,
            "配置档列表",
        ),
        (
            &format!("xrose://local/profiles/{profile_sample}"),
            McpComponent::Status,
            false,
            "配置档摘要与计数",
        ),
        (
            &format!("xrose://local/profiles/{profile_sample}/nodes"),
            McpComponent::Nodes,
            true,
            "节点列表（含虚拟直连和组网出口，支持分页）",
        ),
        (
            &format!("xrose://local/profiles/{profile_sample}/chains"),
            McpComponent::Chains,
            false,
            "代理链定义",
        ),
        (
            &format!("xrose://local/profiles/{profile_sample}/groups"),
            McpComponent::Groups,
            false,
            "出站组、成员与当前选中节点",
        ),
        (
            &format!("xrose://local/profiles/{profile_sample}/routing"),
            McpComponent::Routing,
            true,
            "分流规则、规则分组与默认动作（支持分页）",
        ),
        (
            &format!("xrose://local/profiles/{profile_sample}/rule_sets"),
            McpComponent::Routing,
            false,
            "规则集标签与缓存状态（不含私密来源 URL）",
        ),
        (
            &format!("xrose://local/profiles/{profile_sample}/dns"),
            McpComponent::Dns,
            false,
            "DNS 上游、Fake-IP、Hosts 与最终服务器",
        ),
        (
            &format!("xrose://local/profiles/{profile_sample}/inbounds"),
            McpComponent::Inbounds,
            false,
            "入站监听、TUN 与代理意图",
        ),
        (
            "xrose://local/global/settings",
            McpComponent::Settings,
            false,
            "全局客户端设置",
        ),
        (
            "xrose://local/global/subscriptions",
            McpComponent::Subscriptions,
            false,
            "节点订阅摘要（不含 URL/请求头）",
        ),
        (
            "xrose://local/global/mesh",
            McpComponent::Mesh,
            false,
            "异地组网配置摘要",
        ),
        (
            "xrose://local/runtime/mode",
            McpComponent::Status,
            false,
            "工作模式与组网出口实况",
        ),
        (
            "xrose://local/runtime/core",
            McpComponent::Runtime,
            false,
            "内核进程、已登记版本与能力",
        ),
        (
            "xrose://local/runtime/helper",
            McpComponent::Runtime,
            false,
            "提权助手安装与协议状态",
        ),
        (
            "xrose://local/runtime/updates",
            McpComponent::Runtime,
            false,
            "客户端与内核更新状态",
        ),
        (
            "xrose://local/runtime/system_proxy",
            McpComponent::Runtime,
            false,
            "系统代理与 PAC 意图/实况",
        ),
        (
            "xrose://local/runtime/mesh",
            McpComponent::Mesh,
            false,
            "异地组网运行实况",
        ),
        (
            "xrose://local/runtime/health",
            McpComponent::Runtime,
            false,
            "五维节点健康与场景评分",
        ),
        (
            "xrose://local/runtime/failed_connections",
            McpComponent::Runtime,
            false,
            "近期失败连接分类与修复建议",
        ),
        (
            "xrose://local/runtime/connections",
            McpComponent::Runtime,
            false,
            "实时连接明细（按内核与采集状态报告可用性）",
        ),
        (
            "xrose://local/runtime/traffic",
            McpComponent::Runtime,
            false,
            "实时与累计流量汇总",
        ),
        (
            "xrose://local/runtime/diagnostics",
            McpComponent::Runtime,
            false,
            "网络诊断与追踪状态",
        ),
        (
            "xrose://local/runtime/logs",
            McpComponent::Runtime,
            false,
            "脱敏日志（默认摘要，read.details 可见明细）",
        ),
        (
            "xrose://local/operations",
            McpComponent::Operations,
            false,
            "当前授权发起的提交操作列表",
        ),
    ];

    let visible_resources: Vec<Value> = all_resources
        .iter()
        .filter(|(uri, comp, _, _)| *uri == "xrose://local/catalog" || grant.has_component(*comp))
        .map(|(uri, comp, paginated, desc)| {
            json!({
                "uri": uri,
                "component": comp.as_str(),
                "required_scope": "read",
                "paginated": paginated,
                "description": desc,
            })
        })
        .collect();

    let all_ops = [
        (
            "nodes.set_enabled",
            "config",
            McpComponent::Nodes,
            vec!["config.write"],
            json!({"required": ["node_id", "enabled"], "properties": {"node_id": {"type": "string"}, "enabled": {"type": "boolean"}}}),
        ),
        (
            "nodes.rename",
            "config",
            McpComponent::Nodes,
            vec!["config.write"],
            json!({"required": ["node_id", "name"], "properties": {"node_id": {"type": "string"}, "name": {"type": "string"}}}),
        ),
        (
            "nodes.delete",
            "config",
            McpComponent::Nodes,
            vec!["config.write"],
            json!({"required": ["node_id"], "properties": {"node_id": {"type": "string"}}}),
        ),
        (
            "groups.set_members",
            "config",
            McpComponent::Groups,
            vec!["config.write"],
            json!({"required": ["group_id", "members"], "properties": {"group_id": {"type": "string"}, "members": {"type": "array", "minItems": 1, "uniqueItems": true, "items": {"type": "string"}}}}),
        ),
        (
            "groups.select_node",
            "config",
            McpComponent::Groups,
            vec!["config.write"],
            json!({"required": ["group_id", "node_id"], "properties": {"group_id": {"type": "string"}, "node_id": {"type": "string"}}}),
        ),
        (
            "groups.set_enabled",
            "config",
            McpComponent::Groups,
            vec!["config.write"],
            json!({"required": ["group_id", "enabled"], "properties": {"group_id": {"type": "string"}, "enabled": {"type": "boolean"}}}),
        ),
        (
            "groups.upsert",
            "config",
            McpComponent::Groups,
            vec!["config.write"],
            json!({"required": ["name", "kind"]}),
        ),
        (
            "groups.delete",
            "config",
            McpComponent::Groups,
            vec!["config.write"],
            json!({"required": ["group_id"]}),
        ),
        (
            "routing.set_rule_enabled",
            "config",
            McpComponent::Routing,
            vec!["config.write"],
            json!({"required": ["rule_id", "enabled"], "properties": {"rule_id": {"type": "string"}, "enabled": {"type": "boolean"}}}),
        ),
        (
            "routing.upsert_rule",
            "config",
            McpComponent::Routing,
            vec!["config.write"],
            json!({"required": ["rule"]}),
        ),
        (
            "routing.delete_rule",
            "config",
            McpComponent::Routing,
            vec!["config.write"],
            json!({"required": ["rule_id"]}),
        ),
        (
            "routing.move_rule",
            "config",
            McpComponent::Routing,
            vec!["config.write"],
            json!({"required": ["rule_id", "target_id", "placement"]}),
        ),
        (
            "routing.set_final_action",
            "config",
            McpComponent::Routing,
            vec!["config.write"],
            json!({"required": ["action"]}),
        ),
        (
            "routing.set_preset",
            "config",
            McpComponent::Routing,
            vec!["config.write"],
            json!({"required": ["preset"]}),
        ),
        (
            "routing.upsert_rule_set",
            "config",
            McpComponent::Routing,
            vec!["config.write"],
            json!({"required": ["rule_set"]}),
        ),
        (
            "routing.delete_rule_set",
            "config",
            McpComponent::Routing,
            vec!["config.write"],
            json!({"required": ["rule_set_id"]}),
        ),
        (
            "dns.set_enabled",
            "config",
            McpComponent::Dns,
            vec!["config.write"],
            json!({"required": ["enabled"]}),
        ),
        (
            "dns.set_fake_ip",
            "config",
            McpComponent::Dns,
            vec!["config.write"],
            json!({"required": ["enabled"]}),
        ),
        (
            "dns.set_preset",
            "config",
            McpComponent::Dns,
            vec!["config.write"],
            json!({"required": ["preset"]}),
        ),
        (
            "dns.set_final",
            "config",
            McpComponent::Dns,
            vec!["config.write"],
            json!({"required": ["server_id"], "properties": {"server_id": {"type": "string"}}}),
        ),
        (
            "dns.upsert_server",
            "config",
            McpComponent::Dns,
            vec!["config.write"],
            json!({"required": ["server"]}),
        ),
        (
            "dns.delete_server",
            "config",
            McpComponent::Dns,
            vec!["config.write"],
            json!({"required": ["server_id"]}),
        ),
        (
            "dns.set_hosts",
            "config",
            McpComponent::Dns,
            vec!["config.write"],
            json!({"required": ["hosts"]}),
        ),
        (
            "inbounds.set_enabled",
            "config",
            McpComponent::Inbounds,
            vec!["config.write"],
            json!({"required": ["inbound_id", "enabled"]}),
        ),
        (
            "chains.upsert",
            "config",
            McpComponent::Chains,
            vec!["config.write"],
            json!({"required": ["name", "hops"]}),
        ),
        (
            "chains.delete",
            "config",
            McpComponent::Chains,
            vec!["config.write"],
            json!({"required": ["chain_id"]}),
        ),
        (
            "work_mode.set",
            "config",
            McpComponent::Status,
            vec!["config.write"],
            json!({"required": ["work_mode"]}),
        ),
        (
            "settings.update",
            "config",
            McpComponent::Settings,
            vec!["config.write"],
            json!({"additionalProperties": false, "properties": {"core": {"type": "string"}, "hot_reload": {"type": "boolean"}, "log_level": {"type": "string"}, "system_proxy": {"type": "boolean"}, "pac_enabled": {"type": "boolean"}, "tun_enabled": {"type": "boolean"}, "allow_lan": {"type": "boolean"}, "separate_lan_port": {"type": "boolean"}, "lan_port": {"type": "integer"}}}),
        ),
        (
            "core.apply",
            "action",
            McpComponent::Runtime,
            vec!["runtime.control"],
            json!({"additionalProperties": false}),
        ),
        (
            "core.start",
            "action",
            McpComponent::Runtime,
            vec!["runtime.control"],
            json!({"additionalProperties": false}),
        ),
        (
            "core.stop",
            "action",
            McpComponent::Runtime,
            vec!["runtime.control"],
            json!({"additionalProperties": false}),
        ),
        (
            "core.restart",
            "action",
            McpComponent::Runtime,
            vec!["runtime.control"],
            json!({"additionalProperties": false}),
        ),
        (
            "subscriptions.refresh",
            "action",
            McpComponent::Subscriptions,
            vec!["runtime.control", "config.write"],
            json!({"properties": {"subscription_id": {"type": "string"}}}),
        ),
        (
            "health.urltest",
            "action",
            McpComponent::Runtime,
            vec!["runtime.control"],
            json!({"properties": {"group_id": {"type": "string"}}}),
        ),
        (
            "profiles.switch",
            "action",
            McpComponent::Profiles,
            vec!["runtime.control"],
            json!({"required": ["profile_id"]}),
        ),
        (
            "mesh.start",
            "action",
            McpComponent::Mesh,
            vec!["runtime.control"],
            json!({"required": ["profile_id"]}),
        ),
        (
            "mesh.stop",
            "action",
            McpComponent::Mesh,
            vec!["runtime.control"],
            json!({"required": ["provider"]}),
        ),
    ];

    let visible_ops: Vec<Value> = all_ops
        .into_iter()
        .filter(|(_, _, comp, _, _)| grant.has_component(*comp))
        .map(|(op, kind, comp, scopes, params_schema)| {
            json!({
                "op": op,
                "kind": kind,
                "component": comp.as_str(),
                "base_required_scopes": scopes,
                "params_schema": params_schema,
            })
        })
        .collect();

    json!({
        "active_profile_id": active_profile_id,
        "granted_components": grant.components.iter().map(|c| c.as_str()).collect::<Vec<_>>(),
        "granted_scopes": grant.scopes.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
        "resources": visible_resources,
        "templates": [
            { "uri_template": "xrose://local/profiles/{profile_id}", "component": "status" },
            { "uri_template": "xrose://local/profiles/{profile_id}/{component}", "components": ["nodes", "chains", "groups", "routing", "rule_sets", "dns", "inbounds"] },
            { "uri_template": "xrose://local/operations/{id}", "component": "operations" }
        ],
        "operations": visible_ops,
    })
}

pub(crate) fn read_resource(
    service: &AppService,
    engine: &McpEngine,
    grant: &GrantRecord,
    raw_uri: &str,
    cursor_override: Option<&str>,
    limit_override: Option<usize>,
) -> McpResult<Value> {
    let mut parsed = parse_resource_uri(raw_uri)?;
    if let Some(c) = cursor_override {
        parsed.cursor = Some(c.to_string());
    }
    if let Some(l) = limit_override {
        if l == 0 || l > MAX_PAGE_SIZE {
            return Err(McpError::invalid_request(format!(
                "分页参数 limit 必须在 1..={MAX_PAGE_SIZE} 之间"
            )));
        }
        parsed.limit = Some(l);
    }

    grant.require_scope(McpScope::Read)?;
    if let Some(comp) = parsed.target.required_component() {
        grant.require_component(comp)?;
    }

    let (active_model, settings, revisions) = service.read_model_with_revisions();
    let has_details_scope = grant.has_scope(McpScope::ReadDetails);
    let visibility =
        DetailVisibility::from_grant_and_settings(has_details_scope, settings.privacy_mode);
    let privacy_masked =
        DetailVisibility::is_privacy_suppressed(has_details_scope, settings.privacy_mode);
    let snapshot = service.snapshot();
    let mesh_profiles = service.mesh_profiles();
    let redactor = build_redactor(
        &active_model,
        &snapshot.subscriptions,
        &mesh_profiles,
        service.paths(),
    );
    let observed_at = format_rfc3339_utc(now_unix());
    let active_id = snapshot.active_profile.as_deref();

    let (target_model, target_profile_name, is_active_profile) =
        if let Some(pid) = parsed.target.profile_id() {
            if active_id == Some(pid) {
                (active_model.clone(), active_model.name.clone(), true)
            } else {
                let stored = service
                    .load_profile_readonly(pid)
                    .map_err(|e| McpError::internal(format!("读取配置档 {pid} 失败：{e}")))?
                    .ok_or_else(|| McpError::not_found(format!("配置档不存在：{pid}")))?;
                (std::sync::Arc::new(stored.model), stored.name, false)
            }
        } else {
            (active_model.clone(), active_model.name.clone(), true)
        };

    let mut availability = "available";
    let mut availability_reason: Option<String> = None;
    let mut revision_str: Option<String> = None;
    let mut subdomain_revisions: Option<Value> = None;
    let mut state_token: Option<String> = None;

    let mut data: Value = match &parsed.target {
        ResourceTarget::Catalog => {
            let mut val = catalog_resources_for_grant(grant, active_id);
            val["privacy_mode"] = json!(settings.privacy_mode);
            val["visibility"] = json!(if visibility.is_masked() {
                "masked"
            } else {
                "detailed"
            });
            val
        }
        ResourceTarget::Status => {
            revision_str = Some(revisions.profile_revision_token());
            state_token = Some(service.state_token());
            build_status_view(&snapshot)
        }
        ResourceTarget::Profiles => {
            state_token = Some(service.state_token());
            json!({
                "active_profile": snapshot.active_profile,
                "profiles": snapshot.profiles.iter().map(|p| json!({
                    "id": p.id,
                    "name": sanitize_untrusted(&p.name, 80),
                    "active": snapshot.active_profile.as_deref() == Some(p.id.as_str()),
                    "created_at": p.created_at,
                    "updated_at": p.updated_at,
                })).collect::<Vec<_>>(),
            })
        }
        ResourceTarget::Profile(pid) => {
            if is_active_profile {
                revision_str = Some(revisions.profile_revision_token());
                subdomain_revisions = Some(profile_subdomain_json(&revisions));
            }
            json!({
                "profile_id": pid,
                "active": is_active_profile,
                "editable": is_active_profile,
                "name": sanitize_untrusted(&target_profile_name, 80),
                "work_mode": target_model.work_mode,
                "default_group": target_model.default_group,
                "counts": {
                    "nodes": target_model.nodes.len(),
                    "enabled_nodes": target_model.nodes.iter().filter(|n| n.enabled).count(),
                    "groups": target_model.groups.len(),
                    "rules": target_model.routing.rules.len() + target_model.routing.rule_groups.iter().map(|g| g.rules.len()).sum::<usize>(),
                    "rule_groups": target_model.routing.rule_groups.len(),
                    "rule_sets": target_model.routing.rule_sets.len(),
                    "dns_servers": target_model.dns.servers.len(),
                    "inbounds": target_model.inbounds.len(),
                    "chains": target_model.nodes.iter().filter(|n| n.is_chain()).count(),
                },
            })
        }
        ResourceTarget::ProfileNodes(pid) => {
            if is_active_profile {
                revision_str = Some(revisions.profile_revision_token());
                subdomain_revisions = Some(json!({ "nodes": revisions.nodes }));
            }
            let rev_num = if is_active_profile {
                revisions.nodes
            } else {
                0
            };
            let limit = parsed.limit.unwrap_or(DEFAULT_PAGE_SIZE);
            let offset = decode_cursor(&grant.id, &parsed, rev_num, limit)?;

            let mut entries = Vec::with_capacity(target_model.nodes.len() + 1);
            entries.push(json!({
                "id": DIRECT_VIRTUAL_NODE_ID,
                "name": "直连 (Direct)",
                "source": "virtual_direct",
                "enabled": true,
                "is_chain": false,
            }));
            for node in &target_model.nodes {
                entries.push(project_node(node, &snapshot, is_active_profile, visibility));
            }

            let total = entries.len();
            let items: Vec<Value> = entries.into_iter().skip(offset).take(limit).collect();
            let next_cursor = encode_next_cursor(
                &grant.id,
                &parsed.canonical_uri,
                rev_num,
                limit,
                offset,
                items.len(),
                total,
            );
            json!({
                "profile_id": pid,
                "editable": is_active_profile,
                "total": total,
                "items": items,
                "next_cursor": next_cursor,
            })
        }
        ResourceTarget::ProfileChains(pid) => {
            if is_active_profile {
                revision_str = Some(revisions.profile_revision_token());
                subdomain_revisions = Some(json!({ "chains": revisions.chains }));
            }
            let chains: Vec<Value> = target_model
                .nodes
                .iter()
                .filter(|n| n.is_chain())
                .map(|c| {
                    json!({
                        "id": c.id,
                        "name": sanitize_untrusted(&c.name, 80),
                        "enabled": c.enabled,
                        "hops": c.chain_hops.iter().map(|hop| match hop {
                            ChainHop::Node(id) => json!({ "kind": "node", "id": id }),
                            ChainHop::Group(id) => json!({ "kind": "group", "id": id }),
                        }).collect::<Vec<_>>(),
                    })
                })
                .collect();
            json!({
                "profile_id": pid,
                "editable": is_active_profile,
                "chains": chains,
            })
        }
        ResourceTarget::ProfileGroups(pid) => {
            if is_active_profile {
                revision_str = Some(revisions.profile_revision_token());
                subdomain_revisions = Some(json!({
                    "groups": revisions.groups,
                    "node_selection": revisions.node_selection,
                }));
            }
            json!({
                "profile_id": pid,
                "editable": is_active_profile,
                "default_group": target_model.default_group,
                "groups": target_model.groups.iter().map(|g| project_group(g, &snapshot)).collect::<Vec<_>>(),
            })
        }
        ResourceTarget::ProfileRouting(pid) => {
            if is_active_profile {
                revision_str = Some(revisions.profile_revision_token());
                subdomain_revisions = Some(json!({ "routing": revisions.routing }));
            }
            let rev_num = if is_active_profile {
                revisions.routing
            } else {
                0
            };
            let limit = parsed.limit.unwrap_or(DEFAULT_PAGE_SIZE);
            let offset = decode_cursor(&grant.id, &parsed, rev_num, limit)?;

            let mut flattened: Vec<(Option<&str>, &RouteRule)> = Vec::new();
            for group in &target_model.routing.rule_groups {
                for rule in &group.rules {
                    flattened.push((Some(group.id.as_str()), rule));
                }
            }
            for rule in &target_model.routing.rules {
                flattened.push((None, rule));
            }
            let total = flattened.len();
            let items: Vec<Value> = flattened
                .iter()
                .skip(offset)
                .take(limit)
                .map(|(gid, rule)| project_rule(*gid, rule, visibility))
                .collect();
            let next_cursor = encode_next_cursor(
                &grant.id,
                &parsed.canonical_uri,
                rev_num,
                limit,
                offset,
                items.len(),
                total,
            );
            json!({
                "profile_id": pid,
                "editable": is_active_profile,
                "preset": target_model.routing.preset,
                "final_action": project_action(&target_model.routing.final_action),
                "domain_strategy": target_model.routing.domain_strategy,
                "rule_groups": target_model.routing.rule_groups.iter().map(|g| json!({
                    "id": g.id,
                    "name": sanitize_untrusted(&g.name, 80),
                    "enabled": g.enabled,
                    "rule_count": g.rules.len(),
                })).collect::<Vec<_>>(),
                "total_rules": total,
                "rules": items,
                "next_cursor": next_cursor,
            })
        }
        ResourceTarget::ProfileRuleSets(pid) => {
            if is_active_profile {
                revision_str = Some(revisions.profile_revision_token());
                subdomain_revisions = Some(json!({ "routing": revisions.routing }));
            }
            let updates_by_tag: BTreeMap<&str, _> = snapshot
                .rule_set_updates
                .iter()
                .map(|u| (u.tag.as_str(), u))
                .collect();
            json!({
                "profile_id": pid,
                "editable": is_active_profile,
                "rule_sets": target_model.routing.rule_sets.iter().map(|rs| {
                    let status = updates_by_tag.get(rs.tag.as_str());
                    json!({
                        "id": rs.id,
                        "tag": sanitize_untrusted(&rs.tag, 80),
                        "format": rs.format,
                        "download_detour": rs.download_detour,
                        "update_interval_hours": rs.update_interval_hours,
                        "has_url": !rs.url.is_empty(),
                        "cache_status": status.map(|u| json!({
                            "status": format!("{:?}", u.status).to_ascii_lowercase(),
                            "updated_at": u.updated_at,
                            "error": u.error.as_deref().map(|e| sanitize_untrusted(e, 140)),
                        })),
                    })
                }).collect::<Vec<_>>(),
            })
        }
        ResourceTarget::ProfileDns(pid) => {
            if is_active_profile {
                revision_str = Some(revisions.profile_revision_token());
                subdomain_revisions = Some(json!({ "dns": revisions.dns }));
            }
            let final_server_id = target_model.dns.final_server.as_deref().and_then(|fs| {
                target_model
                    .dns
                    .server_by_id(fs)
                    .or_else(|| target_model.dns.servers.iter().find(|s| s.tag == fs))
                    .map(|s| s.id.clone())
            });
            let host_entries: Vec<Value> = target_model
                .dns
                .hosts
                .iter()
                .map(|(domain, ips)| {
                    let opaque_id = derive_opaque_id(&grant.salt, "host", domain);
                    if visibility.is_masked() {
                        json!({
                            "id": opaque_id,
                            "domain": privacy::mask_magic_dns_suffix(domain),
                            "ip_count": ips.len(),
                            "masked": true,
                        })
                    } else {
                        json!({
                            "id": opaque_id,
                            "domain": sanitize_untrusted(domain, 128),
                            "ips": ips,
                        })
                    }
                })
                .collect();

            json!({
                "profile_id": pid,
                "editable": is_active_profile,
                "enabled": target_model.dns.enabled,
                "fake_ip": target_model.dns.fake_ip,
                "fake_ip_range": target_model.dns.fake_ip_range,
                "fake_ip_filter": if visibility.is_masked() {
                    json!({ "count": target_model.dns.fake_ip_filter.len(), "masked": true })
                } else {
                    json!(target_model.dns.fake_ip_filter)
                },
                "final_server": target_model.dns.final_server,
                "final_server_id": final_server_id,
                "independent_cache": target_model.dns.independent_cache,
                "preset": crate::dns::detect_preset(&target_model.dns),
                "servers": target_model.dns.servers.iter().map(|s| json!({
                    "id": s.id,
                    "tag": sanitize_untrusted(&s.tag, 64),
                    "server_type": s.server_type,
                    "address": if visibility.is_masked() && !s.is_fakeip() && s.address != "system" {
                        mask_server_host(&s.address, visibility)
                    } else {
                        s.address.clone()
                    },
                    "domains": if visibility.is_masked() {
                        json!({ "count": s.domains.len(), "masked": true })
                    } else {
                        json!(s.domains)
                    },
                    "detour": s.detour,
                    "preset_managed": s.is_preset_managed(),
                })).collect::<Vec<_>>(),
                "hosts": host_entries,
            })
        }
        ResourceTarget::ProfileInbounds(pid) => {
            if is_active_profile {
                revision_str = Some(revisions.profile_revision_token());
                subdomain_revisions = Some(json!({ "inbounds": revisions.inbounds }));
            }
            json!({
                "profile_id": pid,
                "editable": is_active_profile,
                "tun_enabled": settings.tun_enabled,
                "system_proxy": settings.system_proxy,
                "pac_enabled": settings.pac_enabled,
                "lan_auth_configured": settings.lan_auth && settings.lan_account.valid(),
                "inbounds": target_model.inbounds.iter().map(|i| json!({
                    "id": i.id,
                    "tag": sanitize_untrusted(&i.tag, 64),
                    "kind": i.kind,
                    "port": i.port,
                    "allow_lan": i.allow_lan,
                    "enabled": i.enabled,
                    "listen": if visibility.is_masked() {
                        privacy::mask_ip_or_cidr(&i.listen)
                    } else {
                        i.listen.clone()
                    },
                })).collect::<Vec<_>>(),
            })
        }
        ResourceTarget::GlobalSettings => {
            revision_str = Some(revisions.settings_revision_token());
            json!({
                "core": settings.core,
                "language": settings.language,
                "listen_host": if visibility.is_masked() {
                    privacy::mask_ip_or_cidr(&settings.listen_host)
                } else {
                    settings.listen_host.clone()
                },
                "mixed_port": settings.mixed_port,
                "allow_lan": settings.allow_lan,
                "separate_lan_port": settings.separate_lan_port,
                "lan_port": settings.lan_port,
                "lan_auth": settings.lan_auth,
                "lan_auth_configured": settings.lan_account.valid(),
                "api_port": settings.api_port,
                "system_proxy": settings.system_proxy,
                "pac_enabled": settings.pac_enabled,
                "tun_enabled": settings.tun_enabled,
                "tun_strict_route": settings.tun_strict_route,
                "outbound_interface_mode": settings.outbound_interface_mode,
                "outbound_interface": if visibility.is_masked() && !settings.outbound_interface.is_empty() {
                    "•••".to_string()
                } else {
                    settings.outbound_interface.clone()
                },
                "hot_reload": settings.hot_reload,
                "log_level": settings.log_level,
                "privacy_mode": settings.privacy_mode,
                "mcp_enabled": settings.mcp_enabled,
                "http_latency_mode": settings.http_latency_mode,
                "traffic_statistics_enabled": settings.traffic_statistics_enabled,
                "show_tray_speed": settings.show_tray_speed,
                "show_tray_indicator": settings.show_tray_indicator,
                "close_to_tray": settings.close_to_tray,
                "hide_dock_icon": settings.hide_dock_icon,
                "start_minimized": settings.start_minimized,
            })
        }
        ResourceTarget::GlobalSubscriptions => {
            revision_str = Some(revisions.subscriptions_revision_token());
            state_token = Some(service.state_token());
            json!({
                "subscriptions": snapshot.subscriptions.iter().map(|sub| json!({
                    "id": sub.id,
                    "name": sanitize_untrusted(&sub.name, 80),
                    "enabled": sub.enabled,
                    "update_interval_secs": sub.update_interval_secs,
                    "has_url": !sub.url.is_empty(),
                    "has_headers": !sub.headers.is_empty(),
                    "last_updated": sub.last_updated,
                    "last_error": sub.last_error.as_deref().map(|e| sanitize_untrusted(e, 160)),
                    "usage": sub.usage,
                    "node_count": snapshot.model.nodes.iter().filter(|n| n.subscription_id.as_deref() == Some(&sub.id)).count(),
                })).collect::<Vec<_>>(),
            })
        }
        ResourceTarget::GlobalMesh => {
            revision_str = Some(revisions.mesh_revision_token());
            state_token = Some(service.state_token());
            json!({
                "work_mode": snapshot.model.work_mode,
                "mesh_mode": snapshot.model.mesh_mode,
                "profiles": mesh_profiles.iter().map(|m| json!({
                    "id": m.id,
                    "name": sanitize_untrusted(&m.name, 80),
                    "provider": m.provider,
                    "auto_reconnect": m.auto_reconnect,
                    "peers_count": m.peers.len(),
                    "peers": if visibility.is_masked() {
                        m.peers.iter().map(|p| privacy::mask_ip_or_cidr(p)).collect::<Vec<_>>()
                    } else {
                        m.peers.clone()
                    },
                    "exit_node_configured": !m.exit_node.is_empty(),
                    "exit_node": (!m.exit_node.is_empty()).then(|| {
                        if visibility.is_masked() {
                            "***".to_string()
                        } else {
                            m.exit_node.clone()
                        }
                    }),
                })).collect::<Vec<_>>(),
            })
        }
        ResourceTarget::RuntimeMode => {
            state_token = Some(service.state_token());
            let running = snapshot.process.phase.is_alive();
            if !running {
                availability = "not_running";
                availability_reason = Some("内核未运行".into());
            }
            json!({
                "desired": {
                    "work_mode": snapshot.model.work_mode,
                    "default_group": snapshot.model.default_group,
                    "mesh_mode": snapshot.model.mesh_mode,
                },
                "effective": if running {
                    json!({
                        "work_mode": snapshot.model.work_mode,
                        "running_proxy_node": snapshot.runtime.running_proxy_node,
                        "managed_nodes": snapshot.runtime.managed_nodes,
                    })
                } else {
                    Value::Null
                },
            })
        }
        ResourceTarget::RuntimeCore => {
            state_token = Some(service.state_token());
            json!({
                "active_core": settings.core,
                "active_versions": settings.active_versions,
                "capabilities": settings.core.capabilities(),
                "process": {
                    "phase": format!("{:?}", snapshot.process.phase).to_ascii_lowercase(),
                    "pid": snapshot.process.pid,
                    "uptime_secs": snapshot.process.started_at.map(|s| now_unix() - s),
                    "last_exit": snapshot.process.last_exit,
                },
                "binaries": snapshot.binaries.iter().map(|b| json!({
                    "core": b.core,
                    "version": b.version,
                    "matches_platform": b.matches_platform(),
                })).collect::<Vec<_>>(),
                "local_binaries": snapshot.local_binaries.iter().map(|(k, v)| (k.clone(), json!({
                    "available": v.available,
                    "info": v.info,
                }))).collect::<BTreeMap<_, _>>(),
                "validation": snapshot.validation,
                "compiled_warnings": snapshot.compiled_warnings,
            })
        }
        ResourceTarget::RuntimeHelper => {
            json!({
                "supported": snapshot.platform.helper_supported,
                "installed": snapshot.platform.helper_installed,
                "available": snapshot.platform.helper_available,
                "needs_update": snapshot.platform.helper_needs_update,
                "tun_protocol": snapshot.platform.helper_tun_protocol,
                "running_tun_protocol": snapshot.platform.helper_running_tun_protocol,
                "mesh_protocol": snapshot.platform.mesh_protocol,
                "running_mesh_protocol": snapshot.platform.helper_running_mesh_protocol,
                "detail": sanitize_untrusted(&snapshot.platform.helper_detail, 160),
            })
        }
        ResourceTarget::RuntimeUpdates => {
            json!({
                "check_app_updates": settings.check_app_updates,
                "last_update_check": settings.last_update_check,
                "updates": snapshot.updates,
            })
        }
        ResourceTarget::RuntimeSystemProxy => {
            state_token = Some(service.state_token());
            json!({
                "desired": {
                    "system_proxy": settings.system_proxy,
                    "pac_enabled": settings.pac_enabled,
                    "mixed_port": settings.mixed_port,
                    "pac_port": settings.pac_port,
                },
                "effective": {
                    "active": snapshot.system_proxy_active,
                    "addresses": snapshot.active_proxy_addresses,
                    "status": snapshot.system_proxy_status,
                },
            })
        }
        ResourceTarget::RuntimeMesh => {
            state_token = Some(service.state_token());
            json!({
                "networks": snapshot.mesh.networks.iter().map(|n| json!({
                    "profile_id": n.profile_id,
                    "provider": n.provider,
                    "phase": format!("{:?}", n.phase).to_ascii_lowercase(),
                    "addresses": if visibility.is_masked() {
                        n.addresses.iter().map(|ip| privacy::mask_ip_or_cidr(ip)).collect::<Vec<_>>()
                    } else {
                        n.addresses.clone()
                    },
                    "peers": n.peers.iter().map(|p| json!({
                        "id": p.id,
                        "name": sanitize_untrusted(&p.name, 64),
                        "online": p.online,
                        "exit_offered": p.offers_exit,
                        "exit_selected": p.exit_selected,
                    })).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
                "reconnecting": snapshot.mesh.reconnecting,
                "errors": snapshot.mesh.connection_errors.iter().map(|(k, v)| (k.clone(), sanitize_untrusted(v, 140))).collect::<BTreeMap<_, _>>(),
            })
        }
        ResourceTarget::RuntimeHealth => {
            state_token = Some(service.state_token());
            let mut entries = BTreeMap::new();
            for (k, v) in snapshot.node_health.iter() {
                let low_latency = v.general.as_ref().and_then(|g| {
                    g.dims
                        .iter()
                        .find(|d| {
                            format!("{:?}", d.dim)
                                .to_ascii_lowercase()
                                .contains("latency")
                        })
                        .map(|d| d.score)
                });
                entries.insert(
                    k.clone(),
                    json!({
                        "score": v.general.as_ref().map(|g| g.score),
                        "grade": v.general.as_ref().map(|g| g.grade),
                        "dims": v.general.as_ref().map(|g| &g.dims),
                        "suitability": {
                            "ai": v.ai_score,
                            "streaming": v.media_score,
                            "low_latency": low_latency,
                        },
                        "reachability": v.reachability.as_ref().map(|r| {
                            if visibility.is_masked() { r.masked_for_privacy() } else { r.clone() }
                        }),
                        "updated_at": v.updated_at,
                        "is_mesh_exit": v.is_mesh_exit,
                    }),
                );
            }
            json!({
                "entries": entries,
                "probe_budget_used_bytes": snapshot.probe_budget_used_bytes,
            })
        }
        ResourceTarget::RuntimeFailedConnections => {
            let fc = &snapshot.failed_connections;
            json!({
                "unfixed_count": fc.unfixed_count,
                "host_offline": fc.host_offline,
                "records": fc.records.iter().map(|r| json!({
                    "id": derive_opaque_id(&grant.salt, "fc", &r.id.to_string()),
                    "domain": if visibility.is_masked() {
                        if r.domain.is_empty() { String::new() } else { privacy::mask_magic_dns_suffix(&r.domain) }
                    } else {
                        sanitize_untrusted(&r.domain, 120)
                    },
                    "suggested_root_domain": r.root_domain.as_deref().map(|rd| {
                        if visibility.is_masked() {
                            privacy::mask_magic_dns_suffix(rd)
                        } else {
                            sanitize_untrusted(rd, 120)
                        }
                    }),
                    "destination_ip": if visibility.is_masked() {
                        privacy::mask_ip_or_cidr(&r.destination_ip)
                    } else {
                        r.destination_ip.clone()
                    },
                    "destination_port": r.destination_port,
                    "network": r.network,
                    "process_name": sanitize_untrusted(&r.process_name, 80),
                    "outbound_label": sanitize_untrusted(&r.outbound_label, 80),
                    "failure_kind": r.failure_kind,
                    "reason_summary": sanitize_untrusted(&r.reason_summary, 160),
                    "count": r.count,
                    "last_seen": r.last_seen,
                    "fixed": r.applied_rule.is_some(),
                })).collect::<Vec<_>>(),
            })
        }
        ResourceTarget::RuntimeConnections => {
            state_token = Some(service.state_token());
            if !snapshot.process.phase.is_alive() {
                availability = "not_running";
                availability_reason = Some("内核未运行".into());
                Value::Null
            } else if !settings.core.capabilities().clash_connections {
                availability = "unsupported";
                availability_reason = Some(format!("{} 不支持连接明细", settings.core));
                Value::Null
            } else if !service.connections_collected() {
                availability = "not_collected";
                availability_reason = Some("连接明细尚未采集或采集未就绪".into());
                Value::Null
            } else {
                let items: Vec<Value> = snapshot
                    .runtime
                    .connections
                    .iter()
                    .take(MAX_PAGE_SIZE)
                    .map(|c| {
                        let host = c.host();
                        json!({
                            "id": derive_opaque_id(&grant.salt, "conn", &c.id),
                            "host": if visibility.is_masked() {
                                mask_server_host(&host, visibility)
                            } else {
                                sanitize_untrusted(&host, 120)
                            },
                            "destination_ip": if visibility.is_masked() {
                                privacy::mask_ip_or_cidr(&c.metadata.destination_ip)
                            } else {
                                c.metadata.destination_ip.clone()
                            },
                            "destination_port": c.metadata.destination_port,
                            "network": c.metadata.network,
                            "process": sanitize_untrusted(&c.metadata.process, 64),
                            "chains": c.chains,
                            "rule": sanitize_untrusted(&c.rule, 80),
                            "upload": c.upload,
                            "download": c.download,
                        })
                    })
                    .collect();
                json!({
                    "total": snapshot.runtime.connections.len(),
                    "items": items,
                })
            }
        }
        ResourceTarget::RuntimeTraffic => {
            if !snapshot.process.phase.is_alive() {
                availability = "not_running";
                availability_reason = Some("内核未运行".into());
                Value::Null
            } else {
                json!({
                    "up_total": snapshot.runtime.up_total,
                    "down_total": snapshot.runtime.down_total,
                    "up_speed": snapshot.runtime.up_speed,
                    "down_speed": snapshot.runtime.down_speed,
                    "statistics_enabled": settings.traffic_statistics_enabled,
                })
            }
        }
        ResourceTarget::RuntimeDiagnostics => {
            json!({
                "doctor": snapshot.doctor,
                "recording_active": snapshot.recording.active,
                "trace": snapshot.trace.as_ref().map(|t| json!({
                    "id": t.id,
                    "phase": t.phase,
                    "success": t.success,
                    "host": if visibility.is_masked() {
                        mask_server_host(&t.host, visibility)
                    } else {
                        sanitize_untrusted(&t.host, 120)
                    },
                    "port": t.port,
                    "rule": t.rule.as_deref().map(|r| sanitize_untrusted(r, 80)),
                    "summary": t.summary.as_deref().map(|s| sanitize_untrusted(s, 160)),
                    "error": t.error.as_deref().map(|e| sanitize_untrusted(e, 160)),
                })),
            })
        }
        ResourceTarget::RuntimeLogs => {
            let logs = service
                .logs()
                .recent(800, crate::settings::LogLevel::Trace, "");
            if visibility.is_masked() {
                let mut counts: BTreeMap<(String, String), (usize, String)> = BTreeMap::new();
                for entry in &logs {
                    let key = (
                        format!("{:?}", entry.stream).to_ascii_lowercase(),
                        format!("{:?}", entry.level).to_ascii_lowercase(),
                    );
                    let cell = counts
                        .entry(key)
                        .or_insert_with(|| (0, entry.timestamp.clone()));
                    cell.0 += 1;
                    if entry.timestamp > cell.1 {
                        cell.1 = entry.timestamp.clone();
                    }
                }
                let summaries: Vec<Value> = counts
                    .into_iter()
                    .map(|((category, level), (count, latest_timestamp))| {
                        json!({
                            "category": category,
                            "level": level,
                            "count": count,
                            "latest_timestamp": latest_timestamp,
                        })
                    })
                    .collect();
                json!({
                    "mode": "summary_only",
                    "events": summaries,
                })
            } else {
                let tail: Vec<Value> = logs
                    .iter()
                    .rev()
                    .take(100)
                    .rev()
                    .map(|entry| {
                        json!({
                            "timestamp": entry.timestamp.clone(),
                            "category": entry.stream,
                            "level": entry.level,
                            "message": sanitize_untrusted(&entry.message, 400),
                        })
                    })
                    .collect();
                json!({
                    "mode": "detailed",
                    "entries": tail,
                })
            }
        }
        ResourceTarget::Operations => {
            let ops = engine
                .list_operations_for_grant(&grant.id)
                .into_iter()
                .map(|op| json!(operation_data(&op)))
                .collect::<Vec<_>>();
            json!({ "operations": ops })
        }
        ResourceTarget::OperationById(id) => {
            let op = engine
                .get_operation_for_grant(&grant.id, id)
                .ok_or_else(|| McpError::not_found(format!("未找到操作记录：{id}")))?;
            operation_data(&op)
        }
    };

    redact_value_strings(redactor.as_ref(), &mut data);

    let mut envelope = Map::new();
    envelope.insert("uri".into(), json!(parsed.canonical_uri));
    envelope.insert("observed_at".into(), json!(observed_at));
    envelope.insert("availability".into(), json!(availability));
    if let Some(reason) = availability_reason {
        envelope.insert("availability_reason".into(), json!(reason));
    }
    if let Some(rev) = revision_str {
        envelope.insert("revision".into(), json!(rev));
    }
    if let Some(sub) = subdomain_revisions {
        envelope.insert("subdomain_revisions".into(), sub);
    }
    if let Some(st) = state_token {
        envelope.insert("state_token".into(), json!(st));
    }
    if privacy_masked {
        envelope.insert("privacy_masked".into(), json!(true));
    }
    envelope.insert("data".into(), data);

    Ok(Value::Object(envelope))
}

pub(crate) fn operation_data(op: &StoredOperation) -> Value {
    let mut map = Map::new();
    map.insert("id".into(), json!(op.id));
    map.insert("phase".into(), json!(op.phase));
    map.insert("persistence".into(), json!(op.persistence));
    map.insert("application".into(), json!(op.application));
    if let Some(sr) = &op.saved_revision {
        map.insert("saved_revision".into(), json!(sr));
    }
    if let Some(ar) = &op.applied_revision {
        map.insert("applied_revision".into(), json!(ar));
    }
    map.insert("core_check".into(), json!(op.core_check));
    if let Some(rb) = &op.rollback_lease {
        map.insert("rollback_lease".into(), json!(rb));
    }
    if let Some(msg) = &op.message {
        map.insert("message".into(), json!(msg));
    }
    map.insert(
        "created_at".into(),
        json!(format_rfc3339_utc(op.created_at)),
    );
    if let Some(fin) = op.finished_at {
        map.insert("finished_at".into(), json!(format_rfc3339_utc(fin)));
    }
    Value::Object(map)
}

pub(crate) fn operation_envelope(op: &StoredOperation) -> Value {
    let mut obj = Map::new();
    obj.insert(
        "operation_uri".into(),
        json!(format!("xrose://local/operations/{}", op.id)),
    );
    obj.insert("observed_at".into(), json!(format_rfc3339_utc(now_unix())));
    obj.insert("availability".into(), json!("available"));
    obj.insert("data".into(), operation_data(op));
    Value::Object(obj)
}

fn profile_subdomain_json(revisions: &ProfileRevisions) -> Value {
    json!({
        "nodes": revisions.nodes,
        "groups": revisions.groups,
        "node_selection": revisions.node_selection,
        "routing": revisions.routing,
        "dns": revisions.dns,
        "inbounds": revisions.inbounds,
        "chains": revisions.chains,
        "work_mode": revisions.work_mode,
    })
}

fn build_status_view(snapshot: &UiSnapshot) -> Value {
    let running = snapshot.process.phase.is_alive();
    json!({
        "app_version": snapshot.app_version,
        "active_profile": snapshot.active_profile,
        "core": snapshot.settings.core,
        "config_dirty": snapshot.config_dirty,
        "auto_reload_pending": snapshot.auto_reload_pending,
        "privacy_mode": snapshot.settings.privacy_mode,
        "desired": {
            "work_mode": snapshot.model.work_mode,
            "default_group": snapshot.model.default_group,
            "core": snapshot.settings.core,
            "tun_enabled": snapshot.settings.tun_enabled,
            "system_proxy": snapshot.settings.system_proxy,
        },
        "effective": if running {
            json!({
                "phase": format!("{:?}", snapshot.process.phase).to_ascii_lowercase(),
                "pid": snapshot.process.pid,
                "system_proxy_active": snapshot.system_proxy_active,
                "active_proxy_addresses": snapshot.active_proxy_addresses,
                "active_tun_interface": snapshot.active_tun_interface,
                "running_proxy_node": snapshot.runtime.running_proxy_node,
                "managed_nodes": snapshot.runtime.managed_nodes,
            })
        } else {
            Value::Null
        },
        "effective_reason": if running { Value::Null } else { json!("内核未运行") },
    })
}

fn project_node(
    node: &crate::model::Node,
    snapshot: &UiSnapshot,
    is_active_profile: bool,
    visibility: DetailVisibility,
) -> Value {
    let source = if node.is_chain() {
        "chain"
    } else if node.id.starts_with("mesh-exit-") {
        "mesh_exit"
    } else if node.subscription_id.is_some() {
        "subscription"
    } else {
        "manual"
    };
    let health = snapshot.node_health.get(&node.id).and_then(|h| {
        h.general
            .as_ref()
            .map(|g| json!({ "score": g.score, "grade": g.grade }))
    });
    let display_name = if is_active_profile {
        snapshot.node_display_name(node)
    } else {
        node.name.as_str()
    };
    json!({
        "id": node.id,
        "name": sanitize_untrusted(display_name, 80),
        "source": source,
        "protocol": node.protocol,
        "server": mask_server_host(&node.server, visibility),
        "port": node.port,
        "enabled": node.enabled,
        "is_chain": node.is_chain(),
        "subscription_id": node.subscription_id,
        "latency_ms": snapshot.latency.get(&node.id).and_then(|l| l.delay_ms),
        "health": health,
    })
}

fn project_group(group: &OutboundGroup, _snapshot: &UiSnapshot) -> Value {
    json!({
        "id": group.id,
        "name": sanitize_untrusted(&group.name, 80),
        "kind": group.kind,
        "enabled": group.enabled,
        "members": group.members,
        "selected": group.selected,
        "active_node": group.active_node(),
    })
}

fn project_matchers(matchers: &Matchers, visibility: DetailVisibility) -> Value {
    if !visibility.is_masked() {
        return json!(matchers);
    }
    let mut kinds = Map::new();
    let counts = [
        ("domains", matchers.domains.len()),
        ("domain_suffixes", matchers.domain_suffixes.len()),
        ("domain_keywords", matchers.domain_keywords.len()),
        ("domain_regexes", matchers.domain_regexes.len()),
        ("geosites", matchers.geosites.len()),
        ("ip_cidrs", matchers.ip_cidrs.len()),
        ("geoips", matchers.geoips.len()),
        ("source_ip_cidrs", matchers.source_ip_cidrs.len()),
        ("ports", matchers.ports.len()),
        ("source_ports", matchers.source_ports.len()),
        ("process_names", matchers.process_names.len()),
        ("process_paths", matchers.process_paths.len()),
        ("rule_sets", matchers.rule_sets.len()),
        ("inbound_tags", matchers.inbound_tags.len()),
        ("protocols", matchers.protocols.len()),
    ];
    for (k, c) in counts {
        if c > 0 {
            kinds.insert(k.into(), json!({ "count": c, "masked": true }));
        }
    }
    if let Some(net) = matchers.network {
        kinds.insert("network".into(), json!(net));
    }
    Value::Object(kinds)
}

fn project_rule(group_id: Option<&str>, rule: &RouteRule, visibility: DetailVisibility) -> Value {
    json!({
        "id": rule.id,
        "group_id": group_id,
        "name": sanitize_untrusted(&rule.name, 80),
        "enabled": rule.enabled,
        "preset_managed": rule.is_preset_managed(),
        "matchers": project_matchers(&rule.matchers, visibility),
        "action": project_action(&rule.action),
    })
}

fn project_action(action: &RouteAction) -> Value {
    let mut obj = json!({
        "kind": action.kind,
        "group": action.group,
    });
    if let Some(exit) = &action.mesh_exit {
        obj["mesh_exit"] = json!({
            "profile_id": exit.profile_id,
            "peer_id": exit.peer_id,
            "provider": exit.provider,
            "name": exit.name,
            "gateway_id": exit.gateway_id,
        });
    }
    obj
}

fn decode_cursor(grant_id: &str, parsed: &ParsedUri, rev: u64, limit: usize) -> McpResult<usize> {
    let Some(raw) = &parsed.cursor else {
        return Ok(0);
    };
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(raw.as_bytes())
        .map_err(|_| McpError::invalid_request("分页游标格式无效"))?;
    let token: CursorToken = serde_json::from_slice(&bytes)
        .map_err(|_| McpError::invalid_request("分页游标内容无效"))?;
    if token.grant_id != grant_id || token.uri != parsed.canonical_uri || token.limit != limit {
        return Err(McpError::stale_cursor(
            "分页游标与当前查询条件不匹配，请重新读取第一页",
        ));
    }
    if token.rev != rev {
        return Err(McpError::stale_cursor(
            "底层配置已变更，分页游标已失效；请重新读取第一页",
        ));
    }
    Ok(token.offset)
}

fn encode_next_cursor(
    grant_id: &str,
    uri: &str,
    rev: u64,
    limit: usize,
    offset: usize,
    page_len: usize,
    total: usize,
) -> Option<String> {
    let next_offset = offset.saturating_add(page_len);
    if next_offset >= total || page_len == 0 {
        return None;
    }
    let token = CursorToken {
        grant_id: grant_id.to_string(),
        uri: uri.to_string(),
        rev,
        limit,
        offset: next_offset,
    };
    let json = serde_json::to_vec(&token).ok()?;
    Some(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json))
}
