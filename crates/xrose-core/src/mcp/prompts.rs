use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::error::{McpError, McpResult};
use super::grants::{GrantRecord, McpComponent, McpScope};
use super::sanitize::{
    DetailVisibility, build_redactor, mask_server_host, redact_value_strings, sanitize_untrusted,
};
use crate::service::AppService;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptArgumentSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptDescriptor {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub arguments: Vec<PromptArgumentSpec>,
}

pub fn list_prompt_descriptors() -> Vec<PromptDescriptor> {
    vec![
        PromptDescriptor {
            name: "diagnose_failed_connections",
            title: "诊断失败连接",
            description: "基于当前脱敏后的失败连接记录与路由状态生成只读诊断提示。",
            arguments: vec![],
        },
        PromptDescriptor {
            name: "explain_route",
            title: "解释分流路径",
            description: "解释指定域名/IP/进程在当前路由配置下的命中规则与建议动作。",
            arguments: vec![PromptArgumentSpec {
                name: "target",
                description: "目标域名或 IP",
                required: true,
            }],
        },
        PromptDescriptor {
            name: "select_ai_outbound",
            title: "优选 AI 出站节点",
            description: "结合节点健康评分与分组状态筛选适合 AI 服务的候选节点（仅建议，不直接改动配置）。",
            arguments: vec![],
        },
        PromptDescriptor {
            name: "audit_dns_and_privacy",
            title: "审计 DNS 与隐私设置",
            description: "检查当前 DNS 分流、fake-ip 与隐私模式配置是否存在潜在泄漏或冲突。",
            arguments: vec![],
        },
    ]
}

pub(crate) fn render_prompt(
    service: &AppService,
    grant: &GrantRecord,
    name: &str,
    arguments: &Value,
) -> McpResult<Value> {
    grant.require_scope(McpScope::Read)?;
    let (model, settings, _) = service.read_model_with_revisions();
    let snapshot = service.snapshot();
    let mesh = service.mesh_profiles();
    let active_id = snapshot.active_profile.as_deref().unwrap_or("default");
    let visibility = DetailVisibility::from_grant_and_settings(
        grant.has_scope(McpScope::ReadDetails),
        settings.privacy_mode,
    );
    let redactor = build_redactor(&model, &snapshot.subscriptions, &mesh, service.paths());

    let mut result = match name {
        "diagnose_failed_connections" => {
            grant.require_component(McpComponent::Runtime)?;
            let records: Vec<Value> = snapshot
                .failed_connections
                .records
                .iter()
                .take(15)
                .map(|r| {
                    json!({
                        "host": if visibility.is_masked() {
                            mask_server_host(r.host(), visibility)
                        } else {
                            sanitize_untrusted(r.host(), 120)
                        },
                        "port": r.destination_port,
                        "failure_kind": r.failure_kind,
                        "outbound": sanitize_untrusted(&r.outbound_label, 64),
                        "reason": sanitize_untrusted(&r.reason_summary, 140),
                    })
                })
                .collect();
            let text = format!(
                "请结合以下 Xrose 当前状态（work_mode={:?}, core={}, unfixed_failed={}）分析失败原因并给出只读建议；可通过 xrose_read 读取 xrose://local/runtime/failed_connections，并使用 xrose_review 与 xrose_plan 预览修改。\n失败记录样本：{}",
                model.work_mode,
                settings.core,
                snapshot.failed_connections.unfixed_count,
                serde_json::to_string_pretty(&records).unwrap_or_default()
            );
            json!({
                "description": "失败连接诊断提示",
                "messages": [
                    { "role": "user", "content": { "type": "text", "text": text } }
                ]
            })
        }
        "explain_route" => {
            grant.require_component(McpComponent::Routing)?;
            let target = arguments
                .get("target")
                .and_then(Value::as_str)
                .map(|s| sanitize_untrusted(s, 200))
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    McpError::invalid_request("explain_route 提示词缺少必填参数 target")
                })?;
            let text = format!(
                "请使用 xrose_review（uri=\"xrose://local/profiles/{active_id}/routing\", sample={{ domain: \"{target}\" }}）和 xrose_read（uri=\"xrose://local/profiles/{active_id}/routing\"），分析目标在当前配置（work_mode={:?}）下的最终出站去向与是否依赖规则集。",
                model.work_mode
            );
            json!({
                "description": "路由解释提示",
                "messages": [
                    { "role": "user", "content": { "type": "text", "text": text } }
                ]
            })
        }
        "select_ai_outbound" => {
            grant.require_component(McpComponent::Nodes)?;
            let candidates: Vec<Value> = model
                .nodes
                .iter()
                .filter(|n| n.enabled && !n.is_chain())
                .take(20)
                .map(|n| {
                    let ai = snapshot.node_health.get(&n.id).and_then(|h| h.ai_score);
                    let general = snapshot
                        .node_health
                        .get(&n.id)
                        .and_then(|h| h.general.as_ref().map(|g| g.score));
                    json!({
                        "id": n.id,
                        "name": sanitize_untrusted(&n.name, 64),
                        "server": mask_server_host(&n.server, visibility),
                        "ai_score": ai,
                        "general_score": general,
                    })
                })
                .collect();
            let text = format!(
                "请基于以下节点健康状态评估适合 AI 服务的候选节点，并说明如要应用变更应通过 xrose_plan 规划 xrose://local/profiles/{active_id}（不直接改动配置）：\n{}",
                serde_json::to_string_pretty(&candidates).unwrap_or_default()
            );
            json!({
                "description": "AI 节点优选提示",
                "messages": [
                    { "role": "user", "content": { "type": "text", "text": text } }
                ]
            })
        }
        "audit_dns_and_privacy" => {
            grant.require_component(McpComponent::Dns)?;
            let summary = json!({
                "privacy_mode": settings.privacy_mode,
                "core": settings.core,
                "work_mode": model.work_mode,
                "dns_enabled": model.dns.enabled,
                "fake_ip": model.dns.fake_ip,
                "final_server": model.dns.final_server,
                "server_count": model.dns.servers.len(),
            });
            let text = format!(
                "请审计以下 Xrose DNS 与隐私摘要，结合 xrose://local/profiles/{active_id}/dns 与 xrose://local/global/settings 检查潜在泄漏或不一致：\n{}",
                serde_json::to_string_pretty(&summary).unwrap_or_default()
            );
            json!({
                "description": "DNS 与隐私审计提示",
                "messages": [
                    { "role": "user", "content": { "type": "text", "text": text } }
                ]
            })
        }
        _ => {
            return Err(McpError::not_found(format!("未知 MCP 提示词：{name}")));
        }
    };

    redact_value_strings(redactor.as_ref(), &mut result);
    Ok(result)
}
