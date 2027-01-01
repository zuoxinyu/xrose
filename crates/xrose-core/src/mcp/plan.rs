use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::error::{McpError, McpResult};
use super::grants::{GrantRecord, MAX_ACTIVE_PLANS_PER_GRANT, McpComponent, McpScope};
use super::resources::parse_resource_uri;
use super::sanitize::{build_redactor, redact_value_strings, sanitize_untrusted};
use crate::adapters;
use crate::dns::{self, DnsPreset};
use crate::mesh::MeshProvider;
use crate::model::{
    AppModel, ChainHop, CoreKind, DnsServer, GroupKind, Placement, RouteAction, RouteActionKind,
    RoutePreset, RouteRule, RuleSet, WorkMode,
};
use crate::service::{AppService, ConfigSubdomain, ProfileRevisions};
use crate::settings::{LogLevel, Settings};
use crate::util::{new_id, now_unix};

pub const DEFAULT_PLAN_TTL_SECS: i64 = 300;
const MAX_CHANGES_PER_PLAN: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanKind {
    Config,
    Action,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpEnvelope {
    pub op: String,
    #[serde(default)]
    pub params: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanRequest {
    pub kind: PlanKind,
    pub target: String,
    #[serde(default)]
    pub base_revision: Option<String>,
    #[serde(default)]
    pub expected_state: Option<String>,
    #[serde(default)]
    pub changes: Option<Vec<OpEnvelope>>,
    #[serde(default)]
    pub action: Option<OpEnvelope>,
    #[serde(default)]
    pub verify_with_core: bool,
    #[serde(default)]
    pub ttl_secs: Option<i64>,
    #[serde(default)]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PlanPlacement {
    Before,
    After,
}

impl From<PlanPlacement> for Placement {
    fn from(value: PlanPlacement) -> Self {
        match value {
            PlanPlacement::Before => Placement::Before,
            PlanPlacement::After => Placement::After,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmptyParams {}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsPatch {
    #[serde(default)]
    pub core: Option<CoreKind>,
    #[serde(default)]
    pub hot_reload: Option<bool>,
    #[serde(default)]
    pub log_level: Option<LogLevel>,
    #[serde(default)]
    pub system_proxy: Option<bool>,
    #[serde(default)]
    pub pac_enabled: Option<bool>,
    #[serde(default)]
    pub tun_enabled: Option<bool>,
    #[serde(default)]
    pub tun_ipv6: Option<bool>,
    #[serde(default)]
    pub allow_lan: Option<bool>,
    #[serde(default)]
    pub separate_lan_port: Option<bool>,
    #[serde(default)]
    pub lan_port: Option<u16>,
    #[serde(default)]
    pub mcp_enabled: Option<Value>,
    #[serde(default)]
    pub privacy_mode: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffItem {
    pub object_id: String,
    pub field: String,
    pub before: Value,
    pub after: Value,
}

#[derive(Debug, Clone)]
pub enum PlanOp {
    NodesSetEnabled {
        node_id: String,
        enabled: bool,
    },
    NodesRename {
        node_id: String,
        name: String,
    },
    NodesDelete {
        node_id: String,
    },

    GroupsSetMembers {
        group_id: String,
        members: Vec<String>,
    },
    GroupsSelectNode {
        group_id: String,
        node_id: String,
    },
    GroupsSetEnabled {
        group_id: String,
        enabled: bool,
    },
    GroupsUpsert {
        group_id: Option<String>,
        name: String,
        kind: GroupKind,
        members: Vec<String>,
        enabled: Option<bool>,
        url: Option<String>,
    },
    GroupsDelete {
        group_id: String,
    },

    RoutingSetRuleEnabled {
        rule_id: String,
        enabled: bool,
    },
    RoutingUpsertRule {
        group_id: Option<String>,
        rule: RouteRule,
    },
    RoutingDeleteRule {
        rule_id: String,
    },
    RoutingMoveRule {
        rule_id: String,
        group_id: Option<String>,
        target_id: String,
        placement: PlanPlacement,
    },
    RoutingSetFinalAction {
        action: RouteAction,
    },
    RoutingSetPreset {
        preset: RoutePreset,
    },
    RoutingUpsertRuleSet {
        rule_set: RuleSet,
    },
    RoutingDeleteRuleSet {
        rule_set_id: String,
    },

    DnsSetEnabled {
        enabled: bool,
    },
    DnsSetFakeIp {
        enabled: bool,
    },
    DnsSetPreset {
        preset: DnsPreset,
    },
    DnsSetFinal {
        server_id: String,
    },
    DnsUpsertServer {
        server: DnsServer,
    },
    DnsDeleteServer {
        server_id: String,
    },
    DnsSetHosts {
        hosts: BTreeMap<String, Vec<String>>,
    },

    WorkModeSet {
        work_mode: WorkMode,
    },
    InboundsSetEnabled {
        inbound_id: String,
        enabled: bool,
    },
    ChainsUpsert {
        chain_id: Option<String>,
        name: String,
        hops: Vec<ChainHop>,
    },
    ChainsDelete {
        chain_id: String,
    },

    SettingsUpdate {
        patch: SettingsPatch,
    },

    CoreApply,
    CoreStart,
    CoreStop,
    CoreRestart,
    SubscriptionsRefresh {
        subscription_id: Option<String>,
    },
    HealthUrltest {
        group_id: Option<String>,
    },
    ProfilesSwitch {
        profile_id: String,
    },
    MeshStart {
        profile_id: String,
    },
    MeshStop {
        provider: MeshProvider,
    },
}

fn parse_params<T: for<'de> Deserialize<'de>>(op: &str, params: Option<Value>) -> McpResult<T> {
    let val = params.unwrap_or_else(|| json!({}));
    serde_json::from_value(val)
        .map_err(|e| McpError::invalid_request(format!("操作 {op} 参数无效：{e}")))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeSetEnabledParams {
    node_id: String,
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeRenameParams {
    node_id: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeDeleteParams {
    node_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupSetMembersParams {
    group_id: String,
    members: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupSelectNodeParams {
    group_id: String,
    node_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupSetEnabledParams {
    group_id: String,
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupUpsertParams {
    #[serde(default)]
    group_id: Option<String>,
    name: String,
    kind: GroupKind,
    #[serde(default)]
    members: Vec<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    url: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupDeleteParams {
    group_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleSetEnabledParams {
    rule_id: String,
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleUpsertParams {
    #[serde(default)]
    group_id: Option<String>,
    rule: RouteRule,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleDeleteParams {
    rule_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleMoveParams {
    rule_id: String,
    #[serde(default)]
    group_id: Option<String>,
    target_id: String,
    placement: PlanPlacement,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FinalActionParams {
    action: RouteAction,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RoutePresetParams {
    preset: RoutePreset,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleSetUpsertParams {
    rule_set: RuleSet,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleSetDeleteParams {
    rule_set_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnabledParams {
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DnsPresetParams {
    preset: DnsPreset,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DnsSetFinalParams {
    #[serde(alias = "tag", alias = "server_tag")]
    server_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DnsUpsertServerParams {
    server: DnsServer,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DnsDeleteServerParams {
    server_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DnsSetHostsParams {
    hosts: BTreeMap<String, Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkModeParams {
    work_mode: WorkMode,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InboundSetEnabledParams {
    inbound_id: String,
    enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChainUpsertParams {
    #[serde(default)]
    chain_id: Option<String>,
    name: String,
    hops: Vec<ChainHop>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChainDeleteParams {
    chain_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubRefreshParams {
    #[serde(default)]
    subscription_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HealthUrltestParams {
    #[serde(default)]
    group_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileIdParams {
    profile_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MeshStopParams {
    provider: MeshProvider,
}

impl PlanOp {
    pub fn from_envelope(env: OpEnvelope) -> McpResult<Self> {
        let op = env.op.as_str();
        match op {
            "nodes.set_enabled" => {
                let p: NodeSetEnabledParams = parse_params(op, env.params)?;
                Ok(Self::NodesSetEnabled {
                    node_id: p.node_id,
                    enabled: p.enabled,
                })
            }
            "nodes.rename" => {
                let p: NodeRenameParams = parse_params(op, env.params)?;
                Ok(Self::NodesRename {
                    node_id: p.node_id,
                    name: p.name,
                })
            }
            "nodes.delete" => {
                let p: NodeDeleteParams = parse_params(op, env.params)?;
                Ok(Self::NodesDelete { node_id: p.node_id })
            }
            "groups.set_members" => {
                let p: GroupSetMembersParams = parse_params(op, env.params)?;
                Ok(Self::GroupsSetMembers {
                    group_id: p.group_id,
                    members: p.members,
                })
            }
            "groups.select_node" => {
                let p: GroupSelectNodeParams = parse_params(op, env.params)?;
                Ok(Self::GroupsSelectNode {
                    group_id: p.group_id,
                    node_id: p.node_id,
                })
            }
            "groups.set_enabled" => {
                let p: GroupSetEnabledParams = parse_params(op, env.params)?;
                Ok(Self::GroupsSetEnabled {
                    group_id: p.group_id,
                    enabled: p.enabled,
                })
            }
            "groups.upsert" => {
                let p: GroupUpsertParams = parse_params(op, env.params)?;
                Ok(Self::GroupsUpsert {
                    group_id: p.group_id,
                    name: p.name,
                    kind: p.kind,
                    members: p.members,
                    enabled: p.enabled,
                    url: p.url,
                })
            }
            "groups.delete" => {
                let p: GroupDeleteParams = parse_params(op, env.params)?;
                Ok(Self::GroupsDelete {
                    group_id: p.group_id,
                })
            }
            "routing.set_rule_enabled" => {
                let p: RuleSetEnabledParams = parse_params(op, env.params)?;
                Ok(Self::RoutingSetRuleEnabled {
                    rule_id: p.rule_id,
                    enabled: p.enabled,
                })
            }
            "routing.upsert_rule" => {
                let p: RuleUpsertParams = parse_params(op, env.params)?;
                Ok(Self::RoutingUpsertRule {
                    group_id: p.group_id,
                    rule: p.rule,
                })
            }
            "routing.delete_rule" => {
                let p: RuleDeleteParams = parse_params(op, env.params)?;
                Ok(Self::RoutingDeleteRule { rule_id: p.rule_id })
            }
            "routing.move_rule" => {
                let p: RuleMoveParams = parse_params(op, env.params)?;
                Ok(Self::RoutingMoveRule {
                    rule_id: p.rule_id,
                    group_id: p.group_id,
                    target_id: p.target_id,
                    placement: p.placement,
                })
            }
            "routing.set_final_action" => {
                let p: FinalActionParams = parse_params(op, env.params)?;
                Ok(Self::RoutingSetFinalAction { action: p.action })
            }
            "routing.set_preset" => {
                let p: RoutePresetParams = parse_params(op, env.params)?;
                Ok(Self::RoutingSetPreset { preset: p.preset })
            }
            "routing.upsert_rule_set" => {
                let p: RuleSetUpsertParams = parse_params(op, env.params)?;
                Ok(Self::RoutingUpsertRuleSet {
                    rule_set: p.rule_set,
                })
            }
            "routing.delete_rule_set" => {
                let p: RuleSetDeleteParams = parse_params(op, env.params)?;
                Ok(Self::RoutingDeleteRuleSet {
                    rule_set_id: p.rule_set_id,
                })
            }
            "dns.set_enabled" => {
                let p: EnabledParams = parse_params(op, env.params)?;
                Ok(Self::DnsSetEnabled { enabled: p.enabled })
            }
            "dns.set_fake_ip" => {
                let p: EnabledParams = parse_params(op, env.params)?;
                Ok(Self::DnsSetFakeIp { enabled: p.enabled })
            }
            "dns.set_preset" => {
                let p: DnsPresetParams = parse_params(op, env.params)?;
                Ok(Self::DnsSetPreset { preset: p.preset })
            }
            "dns.set_final" => {
                let p: DnsSetFinalParams = parse_params(op, env.params)?;
                Ok(Self::DnsSetFinal {
                    server_id: p.server_id,
                })
            }
            "dns.upsert_server" => {
                let p: DnsUpsertServerParams = parse_params(op, env.params)?;
                Ok(Self::DnsUpsertServer { server: p.server })
            }
            "dns.delete_server" => {
                let p: DnsDeleteServerParams = parse_params(op, env.params)?;
                Ok(Self::DnsDeleteServer {
                    server_id: p.server_id,
                })
            }
            "dns.set_hosts" => {
                let p: DnsSetHostsParams = parse_params(op, env.params)?;
                Ok(Self::DnsSetHosts { hosts: p.hosts })
            }
            "work_mode.set" => {
                let p: WorkModeParams = parse_params(op, env.params)?;
                Ok(Self::WorkModeSet {
                    work_mode: p.work_mode,
                })
            }
            "inbounds.set_enabled" => {
                let p: InboundSetEnabledParams = parse_params(op, env.params)?;
                Ok(Self::InboundsSetEnabled {
                    inbound_id: p.inbound_id,
                    enabled: p.enabled,
                })
            }
            "chains.upsert" => {
                let p: ChainUpsertParams = parse_params(op, env.params)?;
                Ok(Self::ChainsUpsert {
                    chain_id: p.chain_id,
                    name: p.name,
                    hops: p.hops,
                })
            }
            "chains.delete" => {
                let p: ChainDeleteParams = parse_params(op, env.params)?;
                Ok(Self::ChainsDelete {
                    chain_id: p.chain_id,
                })
            }
            "settings.update" => {
                let patch: SettingsPatch = parse_params(op, env.params)?;
                Ok(Self::SettingsUpdate { patch })
            }
            "core.apply" => {
                let _: EmptyParams = parse_params(op, env.params)?;
                Ok(Self::CoreApply)
            }
            "core.start" => {
                let _: EmptyParams = parse_params(op, env.params)?;
                Ok(Self::CoreStart)
            }
            "core.stop" => {
                let _: EmptyParams = parse_params(op, env.params)?;
                Ok(Self::CoreStop)
            }
            "core.restart" => {
                let _: EmptyParams = parse_params(op, env.params)?;
                Ok(Self::CoreRestart)
            }
            "subscriptions.refresh" => {
                let p: SubRefreshParams = parse_params(op, env.params)?;
                Ok(Self::SubscriptionsRefresh {
                    subscription_id: p.subscription_id,
                })
            }
            "health.urltest" => {
                let p: HealthUrltestParams = parse_params(op, env.params)?;
                Ok(Self::HealthUrltest {
                    group_id: p.group_id,
                })
            }
            "profiles.switch" => {
                let p: ProfileIdParams = parse_params(op, env.params)?;
                Ok(Self::ProfilesSwitch {
                    profile_id: p.profile_id,
                })
            }
            "mesh.start" => {
                let p: ProfileIdParams = parse_params(op, env.params)?;
                Ok(Self::MeshStart {
                    profile_id: p.profile_id,
                })
            }
            "mesh.stop" => {
                let p: MeshStopParams = parse_params(op, env.params)?;
                Ok(Self::MeshStop {
                    provider: p.provider,
                })
            }
            other => Err(McpError::invalid_request(format!(
                "不支持的操作 op：{other}"
            ))),
        }
    }

    pub fn required_component(&self) -> McpComponent {
        match self {
            Self::NodesSetEnabled { .. } | Self::NodesRename { .. } | Self::NodesDelete { .. } => {
                McpComponent::Nodes
            }
            Self::GroupsSetMembers { .. }
            | Self::GroupsSelectNode { .. }
            | Self::GroupsSetEnabled { .. }
            | Self::GroupsUpsert { .. }
            | Self::GroupsDelete { .. } => McpComponent::Groups,
            Self::RoutingSetRuleEnabled { .. }
            | Self::RoutingUpsertRule { .. }
            | Self::RoutingDeleteRule { .. }
            | Self::RoutingMoveRule { .. }
            | Self::RoutingSetFinalAction { .. }
            | Self::RoutingSetPreset { .. }
            | Self::RoutingUpsertRuleSet { .. }
            | Self::RoutingDeleteRuleSet { .. } => McpComponent::Routing,
            Self::DnsSetEnabled { .. }
            | Self::DnsSetFakeIp { .. }
            | Self::DnsSetPreset { .. }
            | Self::DnsSetFinal { .. }
            | Self::DnsUpsertServer { .. }
            | Self::DnsDeleteServer { .. }
            | Self::DnsSetHosts { .. } => McpComponent::Dns,
            Self::WorkModeSet { .. } => McpComponent::Status,
            Self::InboundsSetEnabled { .. } => McpComponent::Inbounds,
            Self::ChainsUpsert { .. } | Self::ChainsDelete { .. } => McpComponent::Chains,
            Self::SettingsUpdate { .. } => McpComponent::Settings,
            Self::CoreApply | Self::CoreStart | Self::CoreStop | Self::CoreRestart => {
                McpComponent::Runtime
            }
            Self::SubscriptionsRefresh { .. } => McpComponent::Subscriptions,
            Self::HealthUrltest { .. } => McpComponent::Runtime,
            Self::ProfilesSwitch { .. } => McpComponent::Profiles,
            Self::MeshStart { .. } | Self::MeshStop { .. } => McpComponent::Mesh,
        }
    }

    pub fn is_profile_mutation(&self) -> bool {
        !matches!(
            self,
            Self::SettingsUpdate { .. }
                | Self::CoreApply
                | Self::CoreStart
                | Self::CoreStop
                | Self::CoreRestart
                | Self::SubscriptionsRefresh { .. }
                | Self::HealthUrltest { .. }
                | Self::ProfilesSwitch { .. }
                | Self::MeshStart { .. }
                | Self::MeshStop { .. }
        )
    }

    pub fn is_runtime_action(&self) -> bool {
        matches!(
            self,
            Self::CoreApply
                | Self::CoreStart
                | Self::CoreStop
                | Self::CoreRestart
                | Self::SubscriptionsRefresh { .. }
                | Self::HealthUrltest { .. }
                | Self::ProfilesSwitch { .. }
                | Self::MeshStart { .. }
                | Self::MeshStop { .. }
        )
    }
}

#[derive(Debug, Clone)]
pub struct StoredPlan {
    pub plan_id: String,
    pub grant_id: String,
    pub kind: PlanKind,
    pub target: String,
    pub summary: String,
    pub ops: Vec<PlanOp>,
    pub base_revision: Option<String>,
    pub expected_state: Option<String>,
    pub base_revisions: ProfileRevisions,
    pub touched_domains: BTreeSet<ConfigSubdomain>,
    pub touches_settings: bool,
    pub touches_subscriptions: bool,
    pub touches_mesh: bool,
    pub has_profile_mutations: bool,
    pub switches_profile: Option<String>,
    pub requires_tun_or_mesh_helper: bool,
    pub expected_effects: BTreeSet<String>,
    pub required_scopes: BTreeSet<McpScope>,
    pub referenced_groups: BTreeSet<String>,
    pub referenced_nodes: BTreeSet<String>,
    pub referenced_dns_servers: BTreeSet<String>,
    pub diff: Vec<DiffItem>,
    pub effects: Vec<String>,
    pub review: Value,
    pub created_at: i64,
    pub expires_at: i64,
}

#[derive(Default)]
pub struct ApplySimulation {
    pub touched_domains: BTreeSet<ConfigSubdomain>,
    pub touches_settings: bool,
    pub touches_subscriptions: bool,
    pub touches_mesh: bool,
    pub has_profile_mutations: bool,
    pub switches_profile: Option<String>,
    pub requires_core_reload_if_running: bool,
    pub touches_system_control: bool,
    pub requires_tun_or_mesh_helper: bool,
    pub referenced_groups: BTreeSet<String>,
    pub referenced_nodes: BTreeSet<String>,
    pub referenced_dns_servers: BTreeSet<String>,
    pub diff: Vec<DiffItem>,
    pub diff_summary: Vec<String>,
    pub actions: Vec<PlanOp>,
    pub extra_scopes: BTreeSet<McpScope>,
}

pub(crate) fn compute_effects_and_scopes(
    sim: &ApplySimulation,
    core_running: bool,
    hot_reload: bool,
) -> (Vec<String>, BTreeSet<McpScope>) {
    let mut effects = Vec::new();
    let mut scopes = BTreeSet::new();

    if sim.has_profile_mutations || sim.touches_settings {
        scopes.insert(McpScope::ConfigWrite);
        if sim.requires_core_reload_if_running {
            if core_running {
                if hot_reload {
                    effects.push("reload_core".to_string());
                    scopes.insert(McpScope::RuntimeControl);
                } else {
                    effects.push("pending_core_apply".to_string());
                }
            } else {
                effects.push("saved_only_core_stopped".to_string());
            }
        } else {
            effects.push("client_setting_only".to_string());
        }
    }

    if !sim.actions.is_empty() {
        scopes.insert(McpScope::RuntimeControl);
        for action in &sim.actions {
            match action {
                PlanOp::CoreApply => effects.push("core_apply".into()),
                PlanOp::CoreStart => effects.push("core_start".into()),
                PlanOp::CoreStop => effects.push("core_stop".into()),
                PlanOp::CoreRestart => effects.push("core_restart".into()),
                PlanOp::SubscriptionsRefresh { .. } => {
                    effects.push("refresh_subscriptions".into());
                    scopes.insert(McpScope::ConfigWrite);
                }
                PlanOp::HealthUrltest { .. } => effects.push("urltest".into()),
                PlanOp::ProfilesSwitch { .. } => {
                    effects.push("switch_profile".into());
                    scopes.insert(McpScope::ConfigWrite);
                }
                PlanOp::MeshStart { .. } => effects.push("mesh_start".into()),
                PlanOp::MeshStop { .. } => effects.push("mesh_stop".into()),
                _ => {}
            }
        }
    }

    if sim.touches_system_control {
        scopes.insert(McpScope::SystemControl);
        effects.push("system_control".into());
    }
    scopes.extend(sim.extra_scopes.iter().copied());
    effects.sort();
    effects.dedup();
    (effects, scopes)
}

pub(crate) fn verify_plan_preconditions(
    plan: &StoredPlan,
    model: &AppModel,
    settings: &Settings,
    revisions: &ProfileRevisions,
    core_running: bool,
    state_token: &str,
) -> McpResult<()> {
    match plan.kind {
        PlanKind::Config => {
            if plan.has_profile_mutations {
                if revisions.profile_id != plan.base_revisions.profile_id {
                    return Err(McpError::stale_revision(
                        "活动配置档已切换，原计划已失效；请重新规划",
                    ));
                }
                if let Some(tok) = &plan.base_revision {
                    let parsed = ProfileRevisions::parse_profile_revision_token(tok)
                        .ok_or_else(|| McpError::invalid_request("base_revision 格式无效"))?;
                    if parsed.generation != revisions.generation {
                        return Err(McpError::stale_revision(
                            "Xrose 服务实例已重启，原计划已失效；请重新读取后规划",
                        ));
                    }
                    for domain in &plan.touched_domains {
                        if parsed.get(*domain) != revisions.get(*domain) {
                            return Err(McpError::stale_revision(format!(
                                "配置域 {:?} 在规划后已被修改，为避免覆盖最新更改已拒绝提交；请重新规划",
                                domain
                            )));
                        }
                    }
                }
                // Cross-subdomain reference protection.
                for gid in &plan.referenced_groups {
                    if model.group(gid).is_none() {
                        return Err(McpError::stale_revision(format!(
                            "引用的出站组 {gid} 已被删除或不可用，请重新规划"
                        )));
                    }
                }
                for nid in &plan.referenced_nodes {
                    if model.node(nid).is_none() {
                        return Err(McpError::stale_revision(format!(
                            "引用的节点 {nid} 已被删除，请重新规划"
                        )));
                    }
                }
                for sid in &plan.referenced_dns_servers {
                    if model.dns.server_by_id(sid).is_none()
                        && model.dns.servers.iter().all(|s| s.tag != *sid)
                    {
                        return Err(McpError::stale_revision(format!(
                            "引用的 DNS 服务器 {sid} 已被删除，请重新规划"
                        )));
                    }
                }
            }
            if plan.touches_settings
                && let Some(tok) = &plan.base_revision
                && *tok != revisions.settings_revision_token()
            {
                return Err(McpError::stale_revision(
                    "全局设置已被修改，原计划已失效；请重新规划",
                ));
            }
            // If core became running or hot_reload toggled since plan preview, check effect drift.
            let will_reload_now = core_running && settings.hot_reload;
            let planned_reload = plan.expected_effects.contains("reload_core");
            if will_reload_now && !planned_reload && plan.has_profile_mutations {
                return Err(McpError::stale_revision(
                    "内核运行状态已变更（新增热重载副作用），原计划已失效；请重新规划",
                ));
            }
        }
        PlanKind::Action => {
            if let Some(expected) = &plan.expected_state
                && expected != state_token
            {
                return Err(McpError::stale_revision(
                    "运行时状态已变更，expected_state 已失效；请重新读取后规划",
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn apply_changes(
    ops: &[PlanOp],
    model: &mut AppModel,
    settings: &mut Settings,
    require_write_permissions: Option<&GrantRecord>,
    service: Option<&AppService>,
) -> McpResult<ApplySimulation> {
    if ops.is_empty() {
        return Err(McpError::invalid_request("变更列表不能为空"));
    }
    if ops.len() > MAX_CHANGES_PER_PLAN {
        return Err(McpError::payload_too_large(format!(
            "单次规划最多包含 {MAX_CHANGES_PER_PLAN} 条变更"
        )));
    }

    let mut sim = ApplySimulation::default();
    for op in ops {
        if let Some(grant) = require_write_permissions {
            grant.require_component(op.required_component())?;
        }
        apply_single_op(op, model, settings, &mut sim, service)?;
    }
    Ok(sim)
}

fn apply_single_op(
    op: &PlanOp,
    model: &mut AppModel,
    settings: &mut Settings,
    sim: &mut ApplySimulation,
    service: Option<&AppService>,
) -> McpResult<()> {
    match op {
        PlanOp::NodesSetEnabled { node_id, enabled } => {
            let node = model
                .node_mut(node_id)
                .ok_or_else(|| McpError::not_found(format!("节点不存在：{node_id}")))?;
            let before = node.enabled;
            node.enabled = *enabled;
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Nodes);
            sim.diff.push(DiffItem {
                object_id: node.id.clone(),
                field: "enabled".into(),
                before: json!(before),
                after: json!(enabled),
            });
            sim.diff_summary
                .push(format!("nodes.set_enabled: {} -> {}", node.id, enabled));
        }
        PlanOp::NodesRename { node_id, name } => {
            let clean = sanitize_untrusted(name, 80);
            if clean.is_empty() {
                return Err(McpError::invalid_request("节点名称不能为空"));
            }
            let node = model
                .node_mut(node_id)
                .ok_or_else(|| McpError::not_found(format!("节点不存在：{node_id}")))?;
            let before = node.name.clone();
            node.name = clean.clone();
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Nodes);
            sim.diff.push(DiffItem {
                object_id: node.id.clone(),
                field: "name".into(),
                before: json!(before),
                after: json!(clean),
            });
            sim.diff_summary
                .push(format!("nodes.rename: {node_id} -> {clean}"));
        }
        PlanOp::NodesDelete { node_id } => {
            if model.node(node_id).is_none() {
                return Err(McpError::not_found(format!("节点不存在：{node_id}")));
            }
            if !model.node_chain_references(node_id).is_empty() {
                return Err(McpError::validation_failed(format!(
                    "节点 {node_id} 正被代理链引用，无法直接删除"
                )));
            }
            model.remove_node(node_id);
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Nodes);
            sim.touched_domains.insert(ConfigSubdomain::Groups);
            sim.touched_domains.insert(ConfigSubdomain::NodeSelection);
            sim.diff.push(DiffItem {
                object_id: node_id.clone(),
                field: "deleted".into(),
                before: json!(false),
                after: json!(true),
            });
            sim.diff_summary.push(format!("nodes.delete: {node_id}"));
        }
        PlanOp::GroupsSetMembers { group_id, members } => {
            if members.is_empty() {
                return Err(McpError::invalid_request("出站组成员不能为空"));
            }
            let mut seen = BTreeSet::new();
            for member_id in members {
                if !seen.insert(member_id.as_str()) {
                    return Err(McpError::invalid_request(format!(
                        "出站组成员包含重复节点：{member_id}"
                    )));
                }
                if model.node(member_id).is_none() {
                    return Err(McpError::not_found(format!("成员节点不存在：{member_id}")));
                }
                sim.referenced_nodes.insert(member_id.clone());
            }
            let group = model
                .group_mut(group_id)
                .ok_or_else(|| McpError::not_found(format!("出站组不存在：{group_id}")))?;
            let before = group.members.clone();
            group.members = members.clone();
            group.repair();
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Groups);
            sim.touched_domains.insert(ConfigSubdomain::NodeSelection);
            sim.diff.push(DiffItem {
                object_id: group_id.clone(),
                field: "members".into(),
                before: json!(before),
                after: json!(group.members),
            });
            sim.diff_summary.push(format!(
                "groups.set_members: {group_id} ({} members)",
                members.len()
            ));
        }
        PlanOp::GroupsSelectNode { group_id, node_id } => {
            let Some(prev_group) = model.group(group_id) else {
                return Err(McpError::not_found(format!("出站组不存在：{group_id}")));
            };
            let before = prev_group.selected.clone();
            if !model.select_node(group_id, node_id)
                && model
                    .group(group_id)
                    .is_some_and(|g| !g.members.iter().any(|m| m == node_id))
            {
                return Err(McpError::validation_failed(format!(
                    "节点 {node_id} 不在出站组 {group_id} 成员列表中"
                )));
            }
            sim.referenced_groups.insert(group_id.clone());
            sim.referenced_nodes.insert(node_id.clone());
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::NodeSelection);
            sim.diff.push(DiffItem {
                object_id: group_id.clone(),
                field: "selected".into(),
                before: json!(before),
                after: json!(node_id),
            });
            sim.diff_summary
                .push(format!("groups.select_node: {group_id} -> {node_id}"));
        }
        PlanOp::GroupsSetEnabled { group_id, enabled } => {
            let group = model
                .group_mut(group_id)
                .ok_or_else(|| McpError::not_found(format!("出站组不存在：{group_id}")))?;
            let before = group.enabled;
            group.enabled = *enabled;
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Groups);
            sim.diff.push(DiffItem {
                object_id: group_id.clone(),
                field: "enabled".into(),
                before: json!(before),
                after: json!(enabled),
            });
            sim.diff_summary
                .push(format!("groups.set_enabled: {group_id} -> {enabled}"));
        }
        PlanOp::GroupsUpsert {
            group_id,
            name,
            kind,
            members,
            enabled,
            url,
        } => {
            let clean = sanitize_untrusted(name, 64);
            if clean.is_empty() {
                return Err(McpError::invalid_request("出站组名称不能为空"));
            }
            for m in members {
                if model.node(m).is_none() {
                    return Err(McpError::not_found(format!("成员节点不存在：{m}")));
                }
                sim.referenced_nodes.insert(m.clone());
            }
            let obj_id = if let Some(gid) = group_id
                && let Some(existing) = model.group_mut(gid)
            {
                existing.name = clean.clone();
                existing.kind = *kind;
                existing.members = members.clone();
                if let Some(en) = enabled {
                    existing.enabled = *en;
                }
                existing.url = url.clone();
                existing.repair();
                gid.clone()
            } else {
                let mut g = crate::model::OutboundGroup::new(clean.clone(), *kind);
                if let Some(gid) = group_id {
                    g.id = gid.clone();
                }
                g.members = members.clone();
                if let Some(en) = enabled {
                    g.enabled = *en;
                }
                g.url = url.clone();
                g.repair();
                let gid = g.id.clone();
                model.groups.push(g);
                gid
            };
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Groups);
            sim.touched_domains.insert(ConfigSubdomain::NodeSelection);
            sim.diff.push(DiffItem {
                object_id: obj_id,
                field: "group".into(),
                before: json!(group_id.is_some()),
                after: json!({ "name": clean, "kind": kind, "members": members.len() }),
            });
            sim.diff_summary.push(format!("groups.upsert: {clean}"));
        }
        PlanOp::GroupsDelete { group_id } => {
            let Some(group) = model.group(group_id).cloned() else {
                return Err(McpError::not_found(format!("出站组不存在：{group_id}")));
            };
            if let Some(reason) = model.outbound_group_deletion_reason(&group.id) {
                let pid = service
                    .and_then(|s| s.revisions().profile_id)
                    .unwrap_or_else(|| "default".into());
                let mut err = McpError::group_in_use(reason);
                if model.dns.servers.iter().any(|s| {
                    s.detour.as_deref() == Some(group.id.as_str())
                        || s.detour.as_deref() == Some(group.name.as_str())
                }) {
                    err = err.with_object_uri(format!("xrose://local/profiles/{pid}/dns"));
                } else if !model.group_chain_references(&group.id).is_empty() {
                    err = err.with_object_uri(format!("xrose://local/profiles/{pid}/chains"));
                } else {
                    err = err.with_object_uri(format!("xrose://local/profiles/{pid}/routing"));
                }
                return Err(err);
            }
            model.groups.retain(|g| g.id != *group_id);
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Groups);
            sim.diff.push(DiffItem {
                object_id: group_id.clone(),
                field: "deleted".into(),
                before: json!(false),
                after: json!(true),
            });
            sim.diff_summary.push(format!("groups.delete: {group_id}"));
        }
        PlanOp::RoutingSetRuleEnabled { rule_id, enabled } => {
            let rule = model
                .routing
                .all_rules_mut()
                .find(|r| r.id == *rule_id)
                .ok_or_else(|| McpError::not_found(format!("路由规则不存在：{rule_id}")))?;
            let before = rule.enabled;
            let action_group = rule.action.group.clone();
            rule.enabled = *enabled;
            if *enabled && let Some(gid) = action_group {
                sim.referenced_groups.insert(gid);
            }
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Routing);
            sim.diff.push(DiffItem {
                object_id: rule_id.clone(),
                field: "enabled".into(),
                before: json!(before),
                after: json!(enabled),
            });
            sim.diff_summary
                .push(format!("routing.set_rule_enabled: {rule_id} -> {enabled}"));
        }
        PlanOp::RoutingUpsertRule { group_id, rule } => {
            let mut rule = rule.clone();
            if crate::flow::blocks_protected_process(&rule.matchers, &rule.action) {
                return Err(McpError::validation_failed(
                    "不能阻止 Xrose 或提权助手联网，否则会导致代理与组网异常",
                ));
            }
            if rule.action.kind == RouteActionKind::Proxy
                && let Some(gid) = &rule.action.group
            {
                if !model.group(gid).is_some_and(|g| g.enabled) {
                    return Err(McpError::validation_failed("出站组已停用或不存在"));
                }
                sim.referenced_groups.insert(gid.clone());
            } else if rule.action.kind == RouteActionKind::Mesh {
                if rule.action.mesh_exit.is_none() {
                    return Err(McpError::validation_failed("组网分流规则必须指定组网出口"));
                }
                rule.action.group = None;
            } else {
                rule.action.group = None;
                rule.action.mesh_exit = None;
            }
            if rule.id.trim().is_empty() {
                rule.id = AppModel::new_rule_id();
            }
            rule.preset_managed = Some(false);
            let rule_id = rule.id.clone();
            let existed = model.routing.all_rules_mut().any(|r| r.id == rule_id);
            if let Some(existing) = model.routing.all_rules_mut().find(|r| r.id == rule_id) {
                *existing = rule;
            } else if let Some(gid) = group_id {
                let group = model
                    .routing
                    .rule_groups
                    .iter_mut()
                    .find(|g| g.id == *gid)
                    .ok_or_else(|| McpError::not_found(format!("规则分组不存在：{gid}")))?;
                group.rules.push(rule);
            } else {
                let insert_at = model
                    .routing
                    .rules
                    .iter()
                    .position(RouteRule::is_preset_managed)
                    .unwrap_or(model.routing.rules.len());
                model.routing.rules.insert(insert_at, rule);
            }
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Routing);
            sim.diff.push(DiffItem {
                object_id: rule_id.clone(),
                field: "rule".into(),
                before: json!(existed),
                after: json!(true),
            });
            sim.diff_summary
                .push(format!("routing.upsert_rule: {rule_id}"));
        }
        PlanOp::RoutingDeleteRule { rule_id } => {
            let before = model.routing.rules.len()
                + model
                    .routing
                    .rule_groups
                    .iter()
                    .map(|g| g.rules.len())
                    .sum::<usize>();
            model.routing.rules.retain(|r| r.id != *rule_id);
            for g in &mut model.routing.rule_groups {
                g.rules.retain(|r| r.id != *rule_id);
            }
            let after = model.routing.rules.len()
                + model
                    .routing
                    .rule_groups
                    .iter()
                    .map(|g| g.rules.len())
                    .sum::<usize>();
            if before == after {
                return Err(McpError::not_found(format!("路由规则不存在：{rule_id}")));
            }
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Routing);
            sim.diff.push(DiffItem {
                object_id: rule_id.clone(),
                field: "deleted".into(),
                before: json!(false),
                after: json!(true),
            });
            sim.diff_summary
                .push(format!("routing.delete_rule: {rule_id}"));
        }
        PlanOp::RoutingMoveRule {
            rule_id,
            group_id,
            target_id,
            placement,
        } => {
            model
                .routing
                .move_rule_to(rule_id, group_id.as_deref(), target_id, (*placement).into())
                .map_err(|e| McpError::validation_failed(e.to_string()))?;
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Routing);
            sim.diff.push(DiffItem {
                object_id: rule_id.clone(),
                field: "order".into(),
                before: json!(null),
                after: json!({ "target_id": target_id, "placement": placement }),
            });
            sim.diff_summary
                .push(format!("routing.move_rule: {rule_id} -> {target_id}"));
        }
        PlanOp::RoutingSetFinalAction { action } => {
            if action.kind == RouteActionKind::Proxy
                && let Some(gid) = &action.group
            {
                if !model.group(gid).is_some_and(|g| g.enabled) {
                    return Err(McpError::validation_failed("默认出站组已停用或不存在"));
                }
                sim.referenced_groups.insert(gid.clone());
            } else if action.kind == RouteActionKind::Mesh && action.mesh_exit.is_none() {
                return Err(McpError::validation_failed("默认组网动作必须指定组网出口"));
            }
            let before = model.routing.final_action.clone();
            model.routing.final_action = action.clone();
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Routing);
            sim.diff.push(DiffItem {
                object_id: "routing.final_action".into(),
                field: "final_action".into(),
                before: json!(before),
                after: json!(action),
            });
            sim.diff_summary
                .push(format!("routing.set_final_action: {:?}", action.kind));
        }
        PlanOp::RoutingSetPreset { preset } => {
            let before = model.routing.preset;
            model.apply_preset(*preset);
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Routing);
            sim.diff.push(DiffItem {
                object_id: "routing".into(),
                field: "preset".into(),
                before: json!(before),
                after: json!(preset),
            });
            sim.diff_summary
                .push(format!("routing.set_preset: {:?}", preset));
        }
        PlanOp::RoutingUpsertRuleSet { rule_set } => {
            let mut rule_set = rule_set.clone();
            rule_set.ensure_id();
            let id = rule_set.id.clone();
            let existed = model
                .routing
                .rule_sets
                .iter()
                .any(|s| s.id == id || s.tag == rule_set.tag);
            if let Some(existing) = model
                .routing
                .rule_sets
                .iter_mut()
                .find(|s| s.id == id || s.tag == rule_set.tag)
            {
                *existing = rule_set;
            } else {
                model.routing.rule_sets.push(rule_set);
            }
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Routing);
            sim.diff.push(DiffItem {
                object_id: id.clone(),
                field: "rule_set".into(),
                before: json!(existed),
                after: json!(true),
            });
            sim.diff_summary
                .push(format!("routing.upsert_rule_set: {id}"));
        }
        PlanOp::RoutingDeleteRuleSet { rule_set_id } => {
            let before = model.routing.rule_sets.len();
            model
                .routing
                .rule_sets
                .retain(|s| s.id != *rule_set_id && s.tag != *rule_set_id);
            if model.routing.rule_sets.len() == before {
                return Err(McpError::not_found(format!("规则集不存在：{rule_set_id}")));
            }
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Routing);
            sim.diff.push(DiffItem {
                object_id: rule_set_id.clone(),
                field: "deleted".into(),
                before: json!(false),
                after: json!(true),
            });
            sim.diff_summary
                .push(format!("routing.delete_rule_set: {rule_set_id}"));
        }
        PlanOp::DnsSetEnabled { enabled } => {
            let before = model.dns.enabled;
            model.dns.enabled = *enabled;
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Dns);
            sim.diff.push(DiffItem {
                object_id: "dns".into(),
                field: "enabled".into(),
                before: json!(before),
                after: json!(enabled),
            });
            sim.diff_summary.push(format!("dns.set_enabled: {enabled}"));
        }
        PlanOp::DnsSetFakeIp { enabled } => {
            let before = model.dns.fake_ip;
            model.dns.fake_ip = *enabled;
            if *enabled && !model.dns.servers.iter().any(|s| s.is_fakeip()) {
                model.dns.servers.insert(
                    0,
                    DnsServer {
                        id: "dns-preset-fakeip".into(),
                        tag: "fakeip".into(),
                        server_type: crate::model::DnsServerType::FakeIp,
                        address: "fakeip".into(),
                        domains: Vec::new(),
                        detour: None,
                        strategy: None,
                        expect_ips: Vec::new(),
                        client_subnet: None,
                        preset_managed: Some(true),
                    },
                );
            }
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Dns);
            sim.diff.push(DiffItem {
                object_id: "dns".into(),
                field: "fake_ip".into(),
                before: json!(before),
                after: json!(enabled),
            });
            sim.diff_summary.push(format!("dns.set_fake_ip: {enabled}"));
        }
        PlanOp::DnsSetPreset { preset } => {
            let before = crate::dns::detect_preset(&model.dns);
            dns::apply_preset(&mut model.dns, *preset);
            model.dns.ensure_server_ids();
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Dns);
            sim.diff.push(DiffItem {
                object_id: "dns".into(),
                field: "preset".into(),
                before: json!(before),
                after: json!(preset),
            });
            sim.diff_summary
                .push(format!("dns.set_preset: {:?}", preset));
        }
        PlanOp::DnsSetFinal { server_id } => {
            let server = model
                .dns
                .server_by_id(server_id)
                .or_else(|| model.dns.servers.iter().find(|s| s.tag == *server_id))
                .ok_or_else(|| McpError::not_found(format!("DNS 服务器不存在：{server_id}")))?;
            if server.is_fakeip() {
                return Err(McpError::validation_failed("final DNS 不能是 fakeip"));
            }
            let before = model.dns.final_server.clone();
            let sid = server.id.clone();
            let tag = server.tag.clone();
            model.dns.final_server = Some(tag.clone());
            sim.referenced_dns_servers.insert(sid);
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Dns);
            sim.diff.push(DiffItem {
                object_id: "dns".into(),
                field: "final_server".into(),
                before: json!(before),
                after: json!(tag),
            });
            sim.diff_summary.push(format!("dns.set_final: {tag}"));
        }
        PlanOp::DnsUpsertServer { server } => {
            let mut server = server.clone();
            server.ensure_id();
            server.preset_managed = Some(false);
            if let Some(detour) = &server.detour
                && !detour.trim().is_empty()
                && let Some(g) = model.group(detour)
            {
                sim.referenced_groups.insert(g.id.clone());
            }
            let id = server.id.clone();
            let existed = model
                .dns
                .servers
                .iter()
                .any(|s| s.id == id || s.tag == server.tag);
            if let Some(existing) = model
                .dns
                .servers
                .iter_mut()
                .find(|s| s.id == id || s.tag == server.tag)
            {
                *existing = server;
            } else {
                let insert_at = model
                    .dns
                    .servers
                    .iter()
                    .position(|s| !s.is_fakeip() && s.is_preset_managed())
                    .unwrap_or(model.dns.servers.len());
                model.dns.servers.insert(insert_at, server);
            }
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Dns);
            sim.diff.push(DiffItem {
                object_id: id.clone(),
                field: "server".into(),
                before: json!(existed),
                after: json!(true),
            });
            sim.diff_summary.push(format!("dns.upsert_server: {id}"));
        }
        PlanOp::DnsDeleteServer { server_id } => {
            let tag = model
                .dns
                .server_by_id(server_id)
                .or_else(|| model.dns.servers.iter().find(|s| s.tag == *server_id))
                .map(|s| s.tag.clone())
                .ok_or_else(|| McpError::not_found(format!("DNS 服务器不存在：{server_id}")))?;
            if let Some(reason) = dns::deletion_reason(&model.dns, &tag) {
                return Err(McpError::validation_failed(reason));
            }
            model
                .dns
                .servers
                .retain(|s| s.id != *server_id && s.tag != tag);
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Dns);
            sim.diff.push(DiffItem {
                object_id: server_id.clone(),
                field: "deleted".into(),
                before: json!(false),
                after: json!(true),
            });
            sim.diff_summary
                .push(format!("dns.delete_server: {server_id}"));
        }
        PlanOp::DnsSetHosts { hosts } => {
            let before = model.dns.hosts.len();
            model.dns.hosts = hosts.clone();
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Dns);
            sim.diff.push(DiffItem {
                object_id: "dns.hosts".into(),
                field: "hosts_count".into(),
                before: json!(before),
                after: json!(hosts.len()),
            });
            sim.diff_summary
                .push(format!("dns.set_hosts ({} domains)", hosts.len()));
        }
        PlanOp::WorkModeSet { work_mode } => {
            if *work_mode == WorkMode::Proxy && !model.has_usable_default_group(settings.core) {
                return Err(McpError::validation_failed(
                    "请先在默认出站组添加或启用当前内核支持的节点",
                ));
            }
            let before = model.work_mode;
            model.work_mode = *work_mode;
            if *work_mode == WorkMode::Mesh {
                sim.touches_system_control = true;
                sim.requires_tun_or_mesh_helper = true;
            }
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::WorkMode);
            sim.diff.push(DiffItem {
                object_id: "work_mode".into(),
                field: "work_mode".into(),
                before: json!(before),
                after: json!(work_mode),
            });
            sim.diff_summary
                .push(format!("work_mode.set: {:?}", work_mode));
        }
        PlanOp::InboundsSetEnabled {
            inbound_id,
            enabled,
        } => {
            let inbound = model
                .inbounds
                .iter_mut()
                .find(|i| i.id == *inbound_id || i.tag == *inbound_id)
                .ok_or_else(|| McpError::not_found(format!("入站不存在：{inbound_id}")))?;
            let before = inbound.enabled;
            let obj_id = inbound.id.clone();
            if inbound.kind == crate::model::InboundKind::Tun && *enabled {
                sim.touches_system_control = true;
                sim.requires_tun_or_mesh_helper = true;
            }
            if inbound.allow_lan && *enabled {
                sim.touches_system_control = true;
            }
            inbound.enabled = *enabled;
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Inbounds);
            sim.diff.push(DiffItem {
                object_id: obj_id,
                field: "enabled".into(),
                before: json!(before),
                after: json!(enabled),
            });
            sim.diff_summary
                .push(format!("inbounds.set_enabled: {inbound_id} -> {enabled}"));
        }
        PlanOp::ChainsUpsert {
            chain_id,
            name,
            hops,
        } => {
            let clean = sanitize_untrusted(name, 64);
            model
                .validate_chain_draft(chain_id.as_deref(), &clean, hops)
                .map_err(|e| McpError::validation_failed(e.to_string()))?;
            let id = if let Some(id) = chain_id {
                let existing = model
                    .node_mut(id)
                    .filter(|n| n.is_chain())
                    .ok_or_else(|| McpError::not_found(format!("代理链不存在：{id}")))?;
                existing.name = clean.clone();
                existing.chain_hops = hops.clone();
                existing.id.clone()
            } else {
                let mut chain = crate::model::Node::new_chain(clean.clone(), hops.clone());
                chain.sort = model.nodes.len() as i64;
                let id = chain.id.clone();
                model.add_nodes([chain]);
                id
            };
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Chains);
            sim.touched_domains.insert(ConfigSubdomain::Nodes);
            sim.diff.push(DiffItem {
                object_id: id.clone(),
                field: "chain".into(),
                before: json!(chain_id.is_some()),
                after: json!({ "name": clean, "hops": hops.len() }),
            });
            sim.diff_summary.push(format!("chains.upsert: {id}"));
        }
        PlanOp::ChainsDelete { chain_id } => {
            let Some(node) = model.node(chain_id) else {
                return Err(McpError::not_found(format!("代理链不存在：{chain_id}")));
            };
            if !node.is_chain() {
                return Err(McpError::validation_failed("目标节点不是代理链"));
            }
            model.remove_node(chain_id);
            sim.has_profile_mutations = true;
            sim.requires_core_reload_if_running = true;
            sim.touched_domains.insert(ConfigSubdomain::Chains);
            sim.touched_domains.insert(ConfigSubdomain::Nodes);
            sim.diff.push(DiffItem {
                object_id: chain_id.clone(),
                field: "deleted".into(),
                before: json!(false),
                after: json!(true),
            });
            sim.diff_summary.push(format!("chains.delete: {chain_id}"));
        }
        PlanOp::SettingsUpdate { patch } => {
            if patch.mcp_enabled.is_some() || patch.privacy_mode.is_some() {
                return Err(McpError::forbidden(
                    "出于安全原因，禁止通过 MCP 修改 mcp_enabled 或 privacy_mode",
                ));
            }
            if let Some(core) = patch.core {
                let before = settings.core;
                settings.core = core;
                sim.requires_core_reload_if_running = true;
                sim.diff.push(DiffItem {
                    object_id: "settings".into(),
                    field: "core".into(),
                    before: json!(before),
                    after: json!(core),
                });
            }
            if let Some(hr) = patch.hot_reload {
                let before = settings.hot_reload;
                settings.hot_reload = hr;
                if hr {
                    sim.requires_core_reload_if_running = true;
                }
                sim.diff.push(DiffItem {
                    object_id: "settings".into(),
                    field: "hot_reload".into(),
                    before: json!(before),
                    after: json!(hr),
                });
            }
            if let Some(ll) = patch.log_level {
                let before = settings.log_level;
                settings.log_level = ll;
                sim.requires_core_reload_if_running = true;
                sim.diff.push(DiffItem {
                    object_id: "settings".into(),
                    field: "log_level".into(),
                    before: json!(before),
                    after: json!(ll),
                });
            }
            if let Some(sp) = patch.system_proxy {
                let before = settings.system_proxy;
                settings.system_proxy = sp;
                sim.touches_system_control = true;
                sim.requires_core_reload_if_running = true;
                sim.diff.push(DiffItem {
                    object_id: "settings".into(),
                    field: "system_proxy".into(),
                    before: json!(before),
                    after: json!(sp),
                });
            }
            if let Some(pac) = patch.pac_enabled {
                let before = settings.pac_enabled;
                settings.pac_enabled = pac;
                sim.touches_system_control = true;
                sim.requires_core_reload_if_running = true;
                sim.diff.push(DiffItem {
                    object_id: "settings".into(),
                    field: "pac_enabled".into(),
                    before: json!(before),
                    after: json!(pac),
                });
            }
            if let Some(te) = patch.tun_enabled {
                let before = settings.tun_enabled;
                settings.tun_enabled = te;
                settings.sync_inbounds(model);
                sim.touches_system_control = true;
                if te {
                    sim.requires_tun_or_mesh_helper = true;
                }
                sim.requires_core_reload_if_running = true;
                sim.has_profile_mutations = true;
                sim.touched_domains.insert(ConfigSubdomain::Inbounds);
                sim.diff.push(DiffItem {
                    object_id: "settings".into(),
                    field: "tun_enabled".into(),
                    before: json!(before),
                    after: json!(te),
                });
            }
            if let Some(tun_ipv6) = patch.tun_ipv6 {
                let before = settings.tun_ipv6;
                settings.tun_ipv6 = tun_ipv6;
                sim.touches_system_control = true;
                if settings.effective_tun() || model.work_mode == WorkMode::Mesh {
                    sim.requires_core_reload_if_running = true;
                }
                sim.diff.push(DiffItem {
                    object_id: "settings".into(),
                    field: "tun_ipv6".into(),
                    before: json!(before),
                    after: json!(tun_ipv6),
                });
            }
            if let Some(lan) = patch.allow_lan {
                let before = settings.allow_lan;
                settings.allow_lan = lan;
                settings.sync_inbounds(model);
                sim.touches_system_control = true;
                sim.requires_core_reload_if_running = true;
                sim.has_profile_mutations = true;
                sim.touched_domains.insert(ConfigSubdomain::Inbounds);
                sim.diff.push(DiffItem {
                    object_id: "settings".into(),
                    field: "allow_lan".into(),
                    before: json!(before),
                    after: json!(lan),
                });
            }
            if let Some(sep) = patch.separate_lan_port {
                let before = settings.separate_lan_port;
                settings.separate_lan_port = sep;
                settings.sync_inbounds(model);
                sim.touches_system_control = true;
                sim.requires_core_reload_if_running = true;
                sim.has_profile_mutations = true;
                sim.touched_domains.insert(ConfigSubdomain::Inbounds);
                sim.diff.push(DiffItem {
                    object_id: "settings".into(),
                    field: "separate_lan_port".into(),
                    before: json!(before),
                    after: json!(sep),
                });
            }
            if let Some(port) = patch.lan_port {
                if port == 0 {
                    return Err(McpError::invalid_request("lan_port 必须大于 0"));
                }
                let before = settings.lan_port;
                settings.lan_port = port;
                settings.sync_inbounds(model);
                sim.touches_system_control = true;
                sim.requires_core_reload_if_running = true;
                sim.has_profile_mutations = true;
                sim.touched_domains.insert(ConfigSubdomain::Inbounds);
                sim.diff.push(DiffItem {
                    object_id: "settings".into(),
                    field: "lan_port".into(),
                    before: json!(before),
                    after: json!(port),
                });
            }
            sim.touches_settings = true;
            sim.diff_summary.push("settings.update".into());
        }
        PlanOp::CoreApply => {
            if settings.tun_enabled || model.work_mode == WorkMode::Mesh {
                sim.touches_system_control = true;
                sim.requires_tun_or_mesh_helper = true;
            }
            sim.actions.push(op.clone());
            sim.diff_summary.push("core.apply".into());
        }
        PlanOp::CoreStart => {
            if settings.tun_enabled || model.work_mode == WorkMode::Mesh {
                sim.touches_system_control = true;
                sim.requires_tun_or_mesh_helper = true;
            }
            sim.actions.push(op.clone());
            sim.diff_summary.push("core.start".into());
        }
        PlanOp::CoreStop => {
            sim.actions.push(op.clone());
            sim.diff_summary.push("core.stop".into());
        }
        PlanOp::CoreRestart => {
            if settings.tun_enabled || model.work_mode == WorkMode::Mesh {
                sim.touches_system_control = true;
                sim.requires_tun_or_mesh_helper = true;
            }
            sim.actions.push(op.clone());
            sim.diff_summary.push("core.restart".into());
        }
        PlanOp::SubscriptionsRefresh { subscription_id } => {
            if let Some(id) = subscription_id
                && let Some(svc) = service
                && !svc.snapshot().subscriptions.iter().any(|s| s.id == *id)
            {
                return Err(McpError::not_found(format!("订阅不存在：{id}")));
            }
            sim.touches_subscriptions = true;
            sim.extra_scopes.insert(McpScope::ConfigWrite);
            sim.actions.push(op.clone());
            sim.diff_summary.push("subscriptions.refresh".into());
        }
        PlanOp::HealthUrltest { group_id } => {
            if let Some(gid) = group_id
                && model.group(gid).is_none()
            {
                return Err(McpError::not_found(format!("出站组不存在：{gid}")));
            }
            sim.actions.push(op.clone());
            sim.diff_summary.push("health.urltest".into());
        }
        PlanOp::ProfilesSwitch { profile_id } => {
            if let Some(svc) = service
                && !svc.snapshot().profiles.iter().any(|p| p.id == *profile_id)
            {
                return Err(McpError::not_found(format!("配置档不存在：{profile_id}")));
            }
            sim.switches_profile = Some(profile_id.clone());
            sim.extra_scopes.insert(McpScope::ConfigWrite);
            sim.actions.push(op.clone());
            sim.diff_summary
                .push(format!("profiles.switch: {profile_id}"));
        }
        PlanOp::MeshStart { profile_id } => {
            if let Some(svc) = service
                && !svc.mesh_profiles().iter().any(|p| p.id == *profile_id)
            {
                return Err(McpError::not_found(format!("组网配置不存在：{profile_id}")));
            }
            sim.touches_mesh = true;
            sim.actions.push(op.clone());
            sim.diff_summary.push(format!("mesh.start: {profile_id}"));
        }
        PlanOp::MeshStop { provider } => {
            sim.touches_mesh = true;
            sim.actions.push(op.clone());
            sim.diff_summary.push(format!("mesh.stop: {:?}", provider));
        }
    }
    Ok(())
}

pub(crate) async fn create_plan(
    service: &AppService,
    grant: &GrantRecord,
    req: PlanRequest,
) -> McpResult<StoredPlan> {
    // Previewing a plan requires only read scope + readable component permissions.
    grant.require_scope(McpScope::Read)?;

    let parsed_target = parse_resource_uri(&req.target)?;
    if let Some(comp) = parsed_target.target.required_component() {
        grant.require_component(comp)?;
    }

    let (mut candidate_model, mut candidate_settings, base_revisions) =
        service.read_model_with_revisions();
    let core_running = service.is_running();
    let state_token = service.state_token();

    let (ops, is_profile_target, _is_settings_target) = match req.kind {
        PlanKind::Config => {
            if req.expected_state.is_some() || req.action.is_some() {
                return Err(McpError::invalid_request(
                    "kind=config 时禁止传入 expected_state 或 action",
                ));
            }
            let Some(ref base_rev) = req.base_revision else {
                return Err(McpError::invalid_request(
                    "kind=config 时必须提供 base_revision",
                ));
            };
            if base_rev.trim().is_empty()
                || base_rev.len() > 256
                || base_rev.chars().any(char::is_whitespace)
            {
                return Err(McpError::invalid_request("base_revision 格式无效"));
            }
            let Some(envs) = req.changes else {
                return Err(McpError::invalid_request(
                    "kind=config 时必须提供非空 changes 数组",
                ));
            };
            if envs.is_empty() || envs.len() > MAX_CHANGES_PER_PLAN {
                return Err(McpError::invalid_request(format!(
                    "changes 数量必须在 1..={MAX_CHANGES_PER_PLAN} 之间"
                )));
            }

            let mut ops = Vec::with_capacity(envs.len());
            for env in envs {
                let op = PlanOp::from_envelope(env)?;
                if op.is_runtime_action() {
                    return Err(McpError::unsupported_transaction(
                        "kind=config 计划不能包含运行控制动作，请单独建立 action 计划",
                    ));
                }
                ops.push(op);
            }

            match &parsed_target.target {
                super::resources::ResourceTarget::Profile(pid) => {
                    if base_revisions.profile_id.as_deref() != Some(pid.as_str()) {
                        let exists = service.load_profile_readonly(pid).ok().flatten().is_some();
                        if !exists {
                            return Err(McpError::not_found(format!("配置档不存在：{pid}")));
                        }
                        return Err(McpError::stale_revision(format!(
                            "配置档 {pid} 不是当前活动配置档，无法直接规划编辑"
                        )));
                    }
                    if ops.iter().any(|o| !o.is_profile_mutation()) {
                        return Err(McpError::unsupported_transaction(
                            "不支持在同一事务中混用配置档与全局设置修改",
                        ));
                    }
                    (ops, true, false)
                }
                super::resources::ResourceTarget::GlobalSettings => {
                    if *base_rev != base_revisions.settings_revision_token() {
                        return Err(McpError::stale_revision(
                            "全局设置基准版本已过期，请刷新 xrose://local/global/settings 后重试",
                        ));
                    }
                    if !ops
                        .iter()
                        .all(|o| matches!(o, PlanOp::SettingsUpdate { .. }))
                    {
                        return Err(McpError::unsupported_transaction(
                            "xrose://local/global/settings 仅支持 settings.update",
                        ));
                    }
                    (ops, false, true)
                }
                _ => {
                    return Err(McpError::invalid_request(
                        "kind=config 的 target 必须是活动配置档 URI 或 xrose://local/global/settings",
                    ));
                }
            }
        }
        PlanKind::Action => {
            if req.base_revision.is_some() || req.changes.is_some() {
                return Err(McpError::invalid_request(
                    "kind=action 时禁止传入 base_revision 或 changes",
                ));
            }
            let Some(ref expected_state) = req.expected_state else {
                return Err(McpError::invalid_request(
                    "kind=action 时必须提供 expected_state",
                ));
            };
            if expected_state.trim().is_empty()
                || expected_state.len() > 256
                || expected_state.chars().any(char::is_whitespace)
            {
                return Err(McpError::invalid_request("expected_state 格式无效"));
            }
            if *expected_state != state_token {
                return Err(McpError::stale_revision(
                    "运行时状态已变更，expected_state 已过期；请重新读取后规划",
                ));
            }
            let Some(env) = req.action else {
                return Err(McpError::invalid_request("kind=action 时必须提供 action"));
            };
            let op = PlanOp::from_envelope(env)?;
            if !op.is_runtime_action() {
                return Err(McpError::unsupported_transaction(
                    "kind=action 仅支持运行控制动作，请改用 kind=config 规划配置编辑",
                ));
            }
            // Validate action target compatibility.
            match (&parsed_target.target, &op) {
                (
                    super::resources::ResourceTarget::RuntimeCore,
                    PlanOp::CoreApply | PlanOp::CoreStart | PlanOp::CoreStop | PlanOp::CoreRestart,
                )
                | (
                    super::resources::ResourceTarget::GlobalSubscriptions,
                    PlanOp::SubscriptionsRefresh { .. },
                )
                | (super::resources::ResourceTarget::RuntimeHealth, PlanOp::HealthUrltest { .. })
                | (super::resources::ResourceTarget::Profiles, PlanOp::ProfilesSwitch { .. })
                | (
                    super::resources::ResourceTarget::RuntimeMesh
                    | super::resources::ResourceTarget::GlobalMesh,
                    PlanOp::MeshStart { .. } | PlanOp::MeshStop { .. },
                ) => {}
                _ => {
                    return Err(McpError::invalid_request(format!(
                        "目标资源 {} 不支持该运行动作",
                        req.target
                    )));
                }
            }
            (vec![op], false, false)
        }
    };

    let sim = apply_changes(
        &ops,
        &mut candidate_model,
        &mut candidate_settings,
        Some(grant),
        Some(service),
    )?;

    if is_profile_target && let Some(tok) = &req.base_revision {
        let parsed = ProfileRevisions::parse_profile_revision_token(tok)
            .ok_or_else(|| McpError::invalid_request("base_revision 格式无效"))?;
        if parsed.generation != base_revisions.generation {
            return Err(McpError::stale_revision(
                "Xrose 服务实例已重启，基准版本已失效；请重新读取",
            ));
        }
        let mut stale = Vec::new();
        for domain in &sim.touched_domains {
            if parsed.get(*domain) != base_revisions.get(*domain) {
                stale.push(format!("{:?}", domain));
            }
        }
        if !stale.is_empty() {
            return Err(McpError::stale_revision(format!(
                "目标配置域（{}）已发生变更，请刷新后重新规划",
                stale.join(", ")
            )));
        }
    }

    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    if sim.has_profile_mutations || sim.touches_settings {
        errors.extend(candidate_model.validate(candidate_settings.core));
        errors.extend(dns::validate(&candidate_model.dns));
    }

    let ctx = adapters::CompileContext::new(
        &candidate_settings,
        service.paths().data_dir.clone(),
        service.paths().runtime_dir.clone(),
    )
    .with_host_defaults();
    match adapters::adapter_for(candidate_settings.core).compile(
        &candidate_model,
        &candidate_settings,
        &ctx,
    ) {
        Ok(compiled) => warnings = compiled.warnings,
        Err(err) => errors.push(err.to_string()),
    }

    if !errors.is_empty() {
        return Err(McpError::validation_failed(format!(
            "候选配置静态校验未通过：{}",
            errors.join("；")
        ))
        .with_details(json!({ "errors": errors, "warnings": warnings })));
    }

    let mut core_check = "not_run";
    if req.verify_with_core
        && let Ok((_compiled, report)) = service
            .core_manager()
            .validate_ephemeral(
                &candidate_model,
                &candidate_settings,
                candidate_settings.core,
            )
            .await
    {
        if !report.ok {
            return Err(McpError::validation_failed(format!(
                "内核配置校验未通过：{}",
                report.summary()
            ))
            .with_details(json!({ "issues": report.issues })));
        }
        core_check = "passed";
    }

    let (effects, required_scopes) =
        compute_effects_and_scopes(&sim, core_running, candidate_settings.hot_reload);

    let subs = service.snapshot().subscriptions;
    let mesh = service.mesh_profiles();
    let redactor = build_redactor(&candidate_model, &subs, &mesh, service.paths());

    let mut redacted_diff = sim.diff.clone();
    for item in &mut redacted_diff {
        redact_value_strings(redactor.as_ref(), &mut item.before);
        redact_value_strings(redactor.as_ref(), &mut item.after);
        item.object_id = super::sanitize::redact_text(redactor.as_ref(), &item.object_id);
    }

    let mut review = json!({
        "core": candidate_settings.core,
        "findings": warnings.iter().map(|w| json!({
            "code": "adapter_degradation",
            "severity": "warning",
            "message": w,
        })).collect::<Vec<_>>(),
        "core_check": core_check,
    });
    redact_value_strings(redactor.as_ref(), &mut review);

    let now = now_unix();
    let ttl = req.ttl_secs.unwrap_or(DEFAULT_PLAN_TTL_SECS).clamp(30, 900);
    let summary = req
        .summary
        .as_deref()
        .map(|s| sanitize_untrusted(s, 120))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| sim.diff_summary.join("; "));

    let expected_effects: BTreeSet<String> = effects.iter().cloned().collect();

    Ok(StoredPlan {
        plan_id: new_id("plan"),
        grant_id: grant.id.clone(),
        kind: req.kind,
        target: req.target,
        summary,
        ops,
        base_revision: req.base_revision,
        expected_state: req.expected_state,
        base_revisions,
        touched_domains: sim.touched_domains,
        touches_settings: sim.touches_settings,
        touches_subscriptions: sim.touches_subscriptions,
        touches_mesh: sim.touches_mesh,
        has_profile_mutations: sim.has_profile_mutations,
        switches_profile: sim.switches_profile,
        requires_tun_or_mesh_helper: sim.requires_tun_or_mesh_helper,
        expected_effects,
        required_scopes,
        referenced_groups: sim.referenced_groups,
        referenced_nodes: sim.referenced_nodes,
        referenced_dns_servers: sim.referenced_dns_servers,
        diff: redacted_diff,
        effects,
        review,
        created_at: now,
        expires_at: now + ttl,
    })
}

pub(crate) fn plan_to_json(plan: &StoredPlan) -> Value {
    let now = now_unix();
    json!({
        "plan_id": plan.plan_id,
        "expires_in_seconds": (plan.expires_at - now).max(0),
        "diff": plan.diff,
        "effects": plan.effects,
        "required_scopes": plan.required_scopes.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
        "review": plan.review,
        "max_active_plans_per_grant": MAX_ACTIVE_PLANS_PER_GRANT,
    })
}
