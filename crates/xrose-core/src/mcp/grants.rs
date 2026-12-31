use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use base64::Engine;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use super::error::{McpError, McpResult};
use super::sanitize::sanitize_untrusted;
use crate::core::logs::redact_mcp_tokens;
use crate::error::{Error, Result, io_context};
use crate::paths::AppPaths;
use crate::util::{atomic_write_private, new_id, now_unix, sha256_bytes};

pub const MAX_IPC_PAYLOAD_BYTES: usize = 256 * 1024;
pub const MAX_ACTIVE_PLANS_PER_GRANT: usize = 8;
const MAX_AUDIT_ENTRIES: usize = 200;
const READ_LIMIT_PER_MIN: usize = 120;
const PLAN_LIMIT_PER_MIN: usize = 30;
const COMMIT_LIMIT_PER_MIN: usize = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum McpScope {
    #[serde(rename = "read")]
    Read,
    #[serde(rename = "read.details")]
    ReadDetails,
    #[serde(rename = "config.write")]
    ConfigWrite,
    #[serde(rename = "runtime.control")]
    RuntimeControl,
    #[serde(rename = "system.control")]
    SystemControl,
}

impl McpScope {
    pub const ALL: [Self; 5] = [
        Self::Read,
        Self::ReadDetails,
        Self::ConfigWrite,
        Self::RuntimeControl,
        Self::SystemControl,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::ReadDetails => "read.details",
            Self::ConfigWrite => "config.write",
            Self::RuntimeControl => "runtime.control",
            Self::SystemControl => "system.control",
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Read => "只读与预览",
            Self::ReadDetails => "详细明细",
            Self::ConfigWrite => "修改配置",
            Self::RuntimeControl => "运行与测速",
            Self::SystemControl => "系统接管",
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Read => "Read & preview",
            Self::ReadDetails => "Detailed fields",
            Self::ConfigWrite => "Write config",
            Self::RuntimeControl => "Runtime & tests",
            Self::SystemControl => "System control",
        }
    }

    pub const fn description_zh(self) -> &'static str {
        match self {
            Self::Read => "read：查看摘要状态、脱敏配置与变更预览",
            Self::ReadDetails => "read.details：查看域名、地址与日志明细（受桌面隐私模式限制）",
            Self::ConfigWrite => "config.write：提交配置修改方案并应用（不修改系统接管开关）",
            Self::RuntimeControl => "runtime.control：启停或重载内核，以及执行测速与诊断",
            Self::SystemControl => "system.control：更改 TUN、系统代理与异地组网出口",
        }
    }

    pub const fn description_en(self) -> &'static str {
        match self {
            Self::Read => "read: inspect summaries, redacted configuration, and change previews",
            Self::ReadDetails => {
                "read.details: read domains, addresses, and detailed logs (subject to privacy mode)"
            }
            Self::ConfigWrite => {
                "config.write: commit configuration edits (excluding system takeover switches)"
            }
            Self::RuntimeControl => {
                "runtime.control: start, stop, or reload the core, and run probes or diagnostics"
            }
            Self::SystemControl => {
                "system.control: modify TUN, system proxy, and mesh exit settings"
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpComponent {
    Status,
    Nodes,
    Groups,
    Routing,
    Dns,
    Inbounds,
    Chains,
    Profiles,
    Subscriptions,
    Mesh,
    Settings,
    Runtime,
    Operations,
}

impl McpComponent {
    pub const ALL: [Self; 13] = [
        Self::Status,
        Self::Nodes,
        Self::Groups,
        Self::Routing,
        Self::Dns,
        Self::Inbounds,
        Self::Chains,
        Self::Profiles,
        Self::Subscriptions,
        Self::Mesh,
        Self::Settings,
        Self::Runtime,
        Self::Operations,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Nodes => "nodes",
            Self::Groups => "groups",
            Self::Routing => "routing",
            Self::Dns => "dns",
            Self::Inbounds => "inbounds",
            Self::Chains => "chains",
            Self::Profiles => "profiles",
            Self::Subscriptions => "subscriptions",
            Self::Mesh => "mesh",
            Self::Settings => "settings",
            Self::Runtime => "runtime",
            Self::Operations => "operations",
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Status => "状态",
            Self::Nodes => "节点",
            Self::Groups => "出站组",
            Self::Routing => "路由",
            Self::Dns => "DNS",
            Self::Inbounds => "入站",
            Self::Chains => "代理链",
            Self::Profiles => "配置档",
            Self::Subscriptions => "节点订阅",
            Self::Mesh => "异地组网",
            Self::Settings => "设置",
            Self::Runtime => "运行态",
            Self::Operations => "操作记录",
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Status => "Status",
            Self::Nodes => "Nodes",
            Self::Groups => "Outbound groups",
            Self::Routing => "Routing",
            Self::Dns => "DNS",
            Self::Inbounds => "Inbounds",
            Self::Chains => "Proxy chains",
            Self::Profiles => "Profiles",
            Self::Subscriptions => "Subscriptions",
            Self::Mesh => "Mesh",
            Self::Settings => "Settings",
            Self::Runtime => "Runtime",
            Self::Operations => "Operations",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct GrantRecord {
    pub id: String,
    pub name: String,
    pub token_prefix: String,
    pub token_hash: String,
    pub salt: String,
    pub scopes: BTreeSet<McpScope>,
    pub components: BTreeSet<McpComponent>,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    pub revoked_at: Option<i64>,
}

impl Default for GrantRecord {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            token_prefix: String::new(),
            token_hash: String::new(),
            salt: String::new(),
            scopes: BTreeSet::new(),
            components: BTreeSet::new(),
            created_at: 0,
            last_used_at: None,
            revoked_at: None,
        }
    }
}

impl GrantRecord {
    pub fn is_active(&self) -> bool {
        self.revoked_at.is_none()
    }

    pub fn has_scope(&self, scope: McpScope) -> bool {
        self.scopes.contains(&scope)
    }

    pub fn has_component(&self, component: McpComponent) -> bool {
        self.components.contains(&component)
    }

    pub fn require_scope(&self, scope: McpScope) -> McpResult<()> {
        if self.has_scope(scope) {
            Ok(())
        } else {
            Err(McpError::forbidden(format!(
                "当前授权“{}”缺少所需权限作用域 {}",
                self.name,
                scope.as_str()
            )))
        }
    }

    pub fn require_component(&self, component: McpComponent) -> McpResult<()> {
        if self.has_component(component) {
            Ok(())
        } else {
            Err(McpError::forbidden(format!(
                "当前授权“{}”未开放组件 {}",
                self.name,
                component.as_str()
            )))
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssuedGrant {
    pub record: GrantRecord,
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
struct GrantFile {
    grants: Vec<GrantRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AuditEntry {
    pub id: String,
    pub timestamp: i64,
    pub grant_id: String,
    pub grant_name: String,
    pub method: String,
    pub target: String,
    pub ok: bool,
    pub error_code: Option<String>,
    pub summary: String,
}

impl Default for AuditEntry {
    fn default() -> Self {
        Self {
            id: String::new(),
            timestamp: 0,
            grant_id: String::new(),
            grant_name: String::new(),
            method: String::new(),
            target: String::new(),
            ok: false,
            error_code: None,
            summary: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
struct AuditFile {
    entries: Vec<AuditEntry>,
}

#[derive(Debug, Clone, Copy)]
pub enum RateBucketKind {
    Read,
    Plan,
    Commit,
}

#[derive(Default)]
struct RateCounters {
    window_start: Option<Instant>,
    reads: usize,
    plans: usize,
    commits: usize,
}

impl RateCounters {
    fn check_and_record(&mut self, kind: RateBucketKind) -> McpResult<()> {
        let now = Instant::now();
        let reset = self
            .window_start
            .is_none_or(|start| now.duration_since(start) >= Duration::from_secs(60));
        if reset {
            self.window_start = Some(now);
            self.reads = 0;
            self.plans = 0;
            self.commits = 0;
        }
        let (count, limit, label) = match kind {
            RateBucketKind::Read => (&mut self.reads, READ_LIMIT_PER_MIN, "读取"),
            RateBucketKind::Plan => (&mut self.plans, PLAN_LIMIT_PER_MIN, "规划"),
            RateBucketKind::Commit => (&mut self.commits, COMMIT_LIMIT_PER_MIN, "提交"),
        };
        if *count >= limit {
            return Err(McpError::rate_limited(format!(
                "当前授权的{label}请求过于频繁（上限 {limit} 次/分钟），请稍后重试"
            )));
        }
        *count += 1;
        Ok(())
    }
}

struct GrantState {
    grants: Vec<GrantRecord>,
    audit: VecDeque<AuditEntry>,
    rates: HashMap<String, RateCounters>,
    last_persisted_used: HashMap<String, i64>,
}

pub struct GrantManager {
    paths: AppPaths,
    state: Mutex<GrantState>,
    published_grants: ArcSwap<Vec<GrantRecord>>,
    published_audit: ArcSwap<Vec<AuditEntry>>,
}

impl GrantManager {
    pub fn load(paths: AppPaths) -> Self {
        let grants = load_grants(&paths);
        let audit = load_audit(&paths);
        let published_grants = ArcSwap::from_pointee(grants.clone());
        let published_audit = ArcSwap::from_pointee(audit.clone());
        Self {
            paths,
            state: Mutex::new(GrantState {
                grants,
                audit: VecDeque::from(audit),
                rates: HashMap::new(),
                last_persisted_used: HashMap::new(),
            }),
            published_grants,
            published_audit,
        }
    }

    pub fn reload_from_disk(&self) {
        let grants = load_grants(&self.paths);
        let audit = load_audit(&self.paths);
        let mut guard = self.state.lock();
        guard.grants = grants.clone();
        guard.audit = VecDeque::from(audit.clone());
        self.published_grants.store(Arc::new(grants));
        self.published_audit.store(Arc::new(audit));
    }

    pub fn list_grants_arc(&self) -> Arc<Vec<GrantRecord>> {
        self.published_grants.load_full()
    }

    pub fn list_grants(&self) -> Vec<GrantRecord> {
        (*self.list_grants_arc()).clone()
    }

    pub fn list_audit_arc(&self) -> Arc<Vec<AuditEntry>> {
        self.published_audit.load_full()
    }

    pub fn list_audit(&self) -> Vec<AuditEntry> {
        (*self.list_audit_arc()).clone()
    }

    pub fn create_grant(
        &self,
        name: &str,
        mut scopes: BTreeSet<McpScope>,
        mut components: BTreeSet<McpComponent>,
    ) -> Result<IssuedGrant> {
        let clean_name = sanitize_untrusted(name, 48);
        let clean_name = if clean_name.is_empty() {
            "默认客户端".to_string()
        } else {
            clean_name
        };
        if scopes.is_empty() {
            scopes.insert(McpScope::Read);
        }
        if components.is_empty() {
            components.insert(McpComponent::Status);
            components.insert(McpComponent::Operations);
        }
        let token = generate_token();
        let token_hash = sha256_bytes(token.as_bytes());
        let prefix_len = token.len().min(16);
        let record = GrantRecord {
            id: new_id("grant"),
            name: clean_name,
            token_prefix: format!("{}…", &token[..prefix_len]),
            token_hash,
            salt: new_id("salt"),
            scopes,
            components,
            created_at: now_unix(),
            last_used_at: None,
            revoked_at: None,
        };
        let mut guard = self.state.lock();
        guard.grants.push(record.clone());
        save_grants(&self.paths, &guard.grants)?;
        self.published_grants.store(Arc::new(guard.grants.clone()));
        Ok(IssuedGrant { record, token })
    }

    pub fn revoke_grant(&self, id: &str) -> Result<bool> {
        let mut guard = self.state.lock();
        let Some(grant) = guard.grants.iter_mut().find(|g| g.id == id) else {
            return Ok(false);
        };
        if grant.revoked_at.is_none() {
            grant.revoked_at = Some(now_unix());
            save_grants(&self.paths, &guard.grants)?;
            self.published_grants.store(Arc::new(guard.grants.clone()));
        }
        Ok(true)
    }

    pub fn delete_grant(&self, id: &str) -> Result<bool> {
        let mut guard = self.state.lock();
        let before = guard.grants.len();
        guard.grants.retain(|g| g.id != id);
        guard.rates.remove(id);
        let removed = guard.grants.len() != before;
        if removed {
            save_grants(&self.paths, &guard.grants)?;
            self.published_grants.store(Arc::new(guard.grants.clone()));
        }
        Ok(removed)
    }

    pub fn authenticate(&self, token: &str, bucket: RateBucketKind) -> McpResult<GrantRecord> {
        let trimmed = token.trim();
        if !trimmed.starts_with("xrose_mcp_") || trimmed.len() < 18 {
            return Err(McpError::unauthorized("MCP 凭据格式无效"));
        }
        let digest = sha256_bytes(trimmed.as_bytes());
        let now = now_unix();
        let mut guard = self.state.lock();
        let idx = guard
            .grants
            .iter()
            .position(|g| ct_eq(g.token_hash.as_bytes(), digest.as_bytes()))
            .ok_or_else(|| McpError::unauthorized("MCP 凭据无效或已被删除"))?;
        if !guard.grants[idx].is_active() {
            return Err(McpError::unauthorized("MCP 授权已吊销"));
        }
        let grant_id = guard.grants[idx].id.clone();
        guard
            .rates
            .entry(grant_id.clone())
            .or_default()
            .check_and_record(bucket)?;
        guard.grants[idx].last_used_at = Some(now);
        let snapshot = guard.grants[idx].clone();
        self.published_grants.store(Arc::new(guard.grants.clone()));
        let should_persist = guard
            .last_persisted_used
            .get(&grant_id)
            .is_none_or(|prev| now - *prev >= 60);
        if should_persist {
            guard.last_persisted_used.insert(grant_id, now);
            let _ = save_grants(&self.paths, &guard.grants);
        }
        Ok(snapshot)
    }

    pub fn record_audit(
        &self,
        grant: Option<&GrantRecord>,
        method: &str,
        target: &str,
        ok: bool,
        error_code: Option<&str>,
        summary: &str,
    ) {
        let clean_target = redact_mcp_tokens(&sanitize_untrusted(target, 120));
        let clean_summary = redact_mcp_tokens(&sanitize_untrusted(summary, 200));
        let entry = AuditEntry {
            id: new_id("audit"),
            timestamp: now_unix(),
            grant_id: grant.map(|g| g.id.clone()).unwrap_or_default(),
            grant_name: grant
                .map(|g| g.name.clone())
                .unwrap_or_else(|| "未认证".into()),
            method: method.to_string(),
            target: clean_target,
            ok,
            error_code: error_code.map(str::to_string),
            summary: clean_summary,
        };
        let mut guard = self.state.lock();
        guard.audit.push_front(entry);
        while guard.audit.len() > MAX_AUDIT_ENTRIES {
            guard.audit.pop_back();
        }
        let entries: Vec<AuditEntry> = guard.audit.iter().cloned().collect();
        self.published_audit.store(Arc::new(entries.clone()));
        let _ = save_audit(&self.paths, &entries);
    }
}

fn generate_token() -> String {
    let mut raw = [0u8; 32];
    raw[..16].copy_from_slice(&uuid::Uuid::new_v4().into_bytes());
    raw[16..].copy_from_slice(&uuid::Uuid::new_v4().into_bytes());
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
    format!("xrose_mcp_{encoded}")
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn load_grants(paths: &AppPaths) -> Vec<GrantRecord> {
    let Ok(raw) = std::fs::read_to_string(paths.mcp_grants_file()) else {
        return Vec::new();
    };
    serde_json::from_str::<GrantFile>(&raw)
        .map(|mut f| {
            for grant in &mut f.grants {
                if grant.salt.is_empty() {
                    grant.salt = new_id("salt");
                }
            }
            f.grants
        })
        .unwrap_or_default()
}

fn save_grants(paths: &AppPaths, grants: &[GrantRecord]) -> Result<()> {
    let payload = serde_json::to_vec_pretty(&GrantFile {
        grants: grants.to_vec(),
    })?;
    atomic_write_private(&paths.mcp_grants_file(), &payload)
        .map_err(|e| Error::other(format!("保存 MCP 授权失败：{e}")))
}

fn load_audit(paths: &AppPaths) -> Vec<AuditEntry> {
    let Ok(raw) = std::fs::read_to_string(paths.mcp_audit_file()) else {
        return Vec::new();
    };
    serde_json::from_str::<AuditFile>(&raw)
        .map(|f| f.entries)
        .unwrap_or_default()
}

fn save_audit(paths: &AppPaths, entries: &[AuditEntry]) -> Result<()> {
    let payload = serde_json::to_vec_pretty(&AuditFile {
        entries: entries.to_vec(),
    })
    .map_err(|e| io_context(&paths.mcp_audit_file(), std::io::Error::other(e)))?;
    atomic_write_private(&paths.mcp_audit_file(), &payload)
}

#[cfg(test)]
mod tests {
    use super::{McpComponent, McpScope};

    #[test]
    fn scope_and_component_labels_are_localized_and_non_empty() {
        for scope in McpScope::ALL {
            assert!(!scope.as_str().is_empty());
            assert!(!scope.label_zh().is_empty());
            assert!(!scope.label_en().is_empty());
            assert!(scope.description_zh().contains(scope.as_str()));
            assert!(scope.description_en().contains(scope.as_str()));
        }
        for comp in McpComponent::ALL {
            assert!(!comp.as_str().is_empty());
            assert!(!comp.label_zh().is_empty());
            assert!(!comp.label_en().is_empty());
        }
    }
}
