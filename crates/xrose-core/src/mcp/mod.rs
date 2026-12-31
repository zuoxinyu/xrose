pub mod commit;
pub mod error;
pub mod grants;
pub mod ipc;
pub mod owner;
pub mod plan;
pub mod prompts;
pub mod resources;
pub mod review;
pub mod sanitize;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::Result;
use crate::paths::AppPaths;
use crate::service::AppService;
use crate::settings::Settings;
use crate::util::now_unix;

use self::commit::{ActiveRollbackLease, CommitRequest, RollbackProbeHook};
use self::error::{McpError, McpResult};
use self::grants::{
    AuditEntry, GrantManager, GrantRecord, IssuedGrant, MAX_ACTIVE_PLANS_PER_GRANT, McpComponent,
    McpScope, RateBucketKind,
};
use self::ipc::{IpcRequest, IpcResponse, McpIpcServer};
use self::owner::{count_live_instances, endpoint_display};
use self::plan::{PlanRequest, StoredPlan, create_plan, plan_to_json};
use self::prompts::render_prompt;
use self::resources::read_resource;
use self::review::{ReviewRequest, run_review};

const TERMINAL_OPERATION_RETENTION_SECS: i64 = 3600;
const MAX_OPERATIONS_HISTORY: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationStatus {
    Queued,
    Running,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollbackLeaseView {
    pub status: String,
    pub timeout_secs: u64,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredOperation {
    pub id: String,
    pub grant_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_id: Option<String>,
    pub summary: String,
    pub phase: OperationStatus,
    pub persistence: String,
    pub application: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applied_revision: Option<String>,
    pub core_check: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollback_lease: Option<RollbackLeaseView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    pub created_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpOwnerStatus {
    pub enabled: bool,
    pub running: bool,
    pub conflict: bool,
    pub live_instances: usize,
    pub endpoint: String,
    pub instance_id: String,
    pub owner_meta: Option<owner::OwnerMeta>,
}

struct OperationsState {
    by_id: HashMap<String, StoredOperation>,
    order: VecDeque<String>,
    plan_to_op: HashMap<(String, String), String>,
}

impl OperationsState {
    fn new() -> Self {
        Self {
            by_id: HashMap::new(),
            order: VecDeque::new(),
            plan_to_op: HashMap::new(),
        }
    }

    fn prune_expired(&mut self, now: i64) {
        while self.order.len() > MAX_OPERATIONS_HISTORY {
            let Some(oldest_id) = self.order.front().cloned() else {
                break;
            };
            let expired = self.by_id.get(&oldest_id).is_some_and(|op| {
                op.finished_at
                    .is_some_and(|fin| now - fin >= TERMINAL_OPERATION_RETENTION_SECS)
            });
            if !expired {
                break;
            }
            self.order.pop_front();
            if let Some(op) = self.by_id.remove(&oldest_id)
                && let Some(pid) = op.plan_id
            {
                self.plan_to_op.remove(&(op.grant_id, pid));
            }
        }
    }
}

pub struct McpEngine {
    paths: AppPaths,
    endpoint_arc: Arc<String>,
    pub grants: GrantManager,
    plans: Mutex<HashMap<(String, String), StoredPlan>>,
    operations: Mutex<OperationsState>,
    rollback_leases: Mutex<HashMap<String, ActiveRollbackLease>>,
    rollback_probe: Mutex<Option<RollbackProbeHook>>,
    #[cfg(test)]
    rollback_timeout_override: Mutex<Option<std::time::Duration>>,
    ipc_server: Mutex<Option<McpIpcServer>>,
    running: std::sync::atomic::AtomicBool,
    conflict: std::sync::atomic::AtomicBool,
}

impl McpEngine {
    pub fn new(paths: AppPaths) -> Self {
        let endpoint_arc = Arc::new(endpoint_display(&paths));
        let grants = GrantManager::load(paths.clone());
        Self {
            paths,
            endpoint_arc,
            grants,
            plans: Mutex::new(HashMap::new()),
            operations: Mutex::new(OperationsState::new()),
            rollback_leases: Mutex::new(HashMap::new()),
            rollback_probe: Mutex::new(None),
            #[cfg(test)]
            rollback_timeout_override: Mutex::new(None),
            ipc_server: Mutex::new(None),
            running: std::sync::atomic::AtomicBool::new(false),
            conflict: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn has_conflict(&self) -> bool {
        self.conflict.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn endpoint_arc(&self) -> Arc<String> {
        self.endpoint_arc.clone()
    }

    pub fn endpoint(&self) -> String {
        (*self.endpoint_arc).clone()
    }

    pub fn status(&self, settings: &Settings) -> McpOwnerStatus {
        McpOwnerStatus {
            enabled: settings.mcp_enabled,
            running: self.is_running(),
            conflict: self.has_conflict(),
            live_instances: count_live_instances(&self.paths),
            endpoint: self.endpoint(),
            instance_id: self.paths.instance_id(),
            owner_meta: owner::OwnerMeta::read(&self.paths),
        }
    }

    pub fn start_owner(
        self: &Arc<Self>,
        service: &AppService,
        rt: tokio::runtime::Handle,
    ) -> Result<()> {
        let mut server_slot = self.ipc_server.lock();
        if server_slot.is_some() {
            self.conflict
                .store(false, std::sync::atomic::Ordering::Release);
            return Ok(());
        }
        let live = count_live_instances(&self.paths);
        if live > 1 {
            self.conflict
                .store(true, std::sync::atomic::Ordering::Release);
            return Err(crate::Error::other(
                "检测到同一数据目录存在多个运行中的 Xrose 实例，已暂停启动 MCP 服务",
            ));
        }
        self.conflict
            .store(false, std::sync::atomic::Ordering::Release);

        let engine = Arc::clone(self);
        let svc = service.clone();
        let server = McpIpcServer::start(self.paths.clone(), rt, move |req| {
            let engine = Arc::clone(&engine);
            let svc = svc.clone();
            async move { engine.dispatch_request(&svc, req).await }
        })?;
        *server_slot = Some(server);
        self.running
            .store(true, std::sync::atomic::Ordering::Release);
        Ok(())
    }

    pub fn stop_owner(&self) {
        {
            let mut leases = self.rollback_leases.lock();
            for (_, mut lease) in leases.drain() {
                lease.cancel();
            }
        }
        if let Some(server) = self.ipc_server.lock().take() {
            server.stop();
        }
        self.running
            .store(false, std::sync::atomic::Ordering::Release);
        self.conflict
            .store(false, std::sync::atomic::Ordering::Release);
    }

    pub fn list_grants_arc(&self) -> Arc<Vec<GrantRecord>> {
        self.grants.list_grants_arc()
    }

    pub fn list_grants(&self) -> Vec<GrantRecord> {
        self.grants.list_grants()
    }

    pub fn list_audit_arc(&self) -> Arc<Vec<AuditEntry>> {
        self.grants.list_audit_arc()
    }

    pub fn list_audit(&self) -> Vec<AuditEntry> {
        self.grants.list_audit()
    }

    pub fn create_grant(
        &self,
        name: &str,
        scopes: std::collections::BTreeSet<McpScope>,
        components: std::collections::BTreeSet<McpComponent>,
    ) -> Result<IssuedGrant> {
        self.grants.create_grant(name, scopes, components)
    }

    pub fn revoke_grant(&self, id: &str) -> Result<bool> {
        let revoked = self.grants.revoke_grant(id)?;
        if revoked {
            self.plans.lock().retain(|(gid, _), _| gid != id);
            let mut leases = self.rollback_leases.lock();
            leases.retain(|_, lease| lease.grant_id != id);
        }
        Ok(revoked)
    }

    pub fn delete_grant(&self, id: &str) -> Result<bool> {
        let deleted = self.grants.delete_grant(id)?;
        if deleted {
            self.plans.lock().retain(|(gid, _), _| gid != id);
            let mut leases = self.rollback_leases.lock();
            leases.retain(|_, lease| lease.grant_id != id);
        }
        Ok(deleted)
    }

    pub fn set_rollback_probe_for_test(&self, hook: Option<RollbackProbeHook>) {
        *self.rollback_probe.lock() = hook;
    }

    #[cfg(test)]
    pub fn set_rollback_timeout_override_for_test(&self, dur: Option<std::time::Duration>) {
        *self.rollback_timeout_override.lock() = dur;
    }

    pub(crate) fn rollback_sleep_duration(&self, timeout_secs: u64) -> std::time::Duration {
        #[cfg(test)]
        if let Some(d) = *self.rollback_timeout_override.lock() {
            return d;
        }
        std::time::Duration::from_secs(timeout_secs)
    }

    pub(crate) fn run_immediate_probe(&self) -> Option<bool> {
        self.rollback_probe.lock().clone().map(|f| f())
    }

    pub(crate) fn run_expiry_probe(&self) -> bool {
        self.rollback_probe.lock().clone().is_some_and(|f| f())
    }

    pub(crate) fn insert_rollback_lease(&self, lease: ActiveRollbackLease) {
        self.rollback_leases
            .lock()
            .insert(lease.operation_id.clone(), lease);
    }

    pub(crate) fn remove_rollback_lease(&self, operation_id: &str) {
        self.rollback_leases.lock().remove(operation_id);
    }

    pub(crate) fn confirm_rollback_for_operation(
        &self,
        grant_id: &str,
        operation_id: &str,
    ) -> McpResult<bool> {
        let mut leases = self.rollback_leases.lock();
        let Some(mut lease) = leases.remove(operation_id) else {
            return Ok(false);
        };
        if lease.grant_id != grant_id {
            leases.insert(operation_id.to_string(), lease);
            return Err(McpError::not_found("操作不存在或不属于当前授权"));
        }
        if now_unix() > lease.deadline {
            return Err(McpError::plan_expired("回滚租约已超时"));
        }
        lease.confirm();
        drop(leases);
        self.update_operation(operation_id, |op| {
            op.phase = OperationStatus::Succeeded;
            op.application = "applied".into();
            if let Some(rb) = op.rollback_lease.as_mut() {
                rb.status = "confirmed".into();
            }
            op.message = Some("已确认保留新配置，自动回滚定时器已取消".into());
            op.finished_at = Some(now_unix());
        });
        Ok(true)
    }

    pub(crate) fn store_plan(&self, plan: StoredPlan) -> McpResult<()> {
        let mut guard = self.plans.lock();
        let now = now_unix();
        guard.retain(|_, p| p.expires_at > now);
        let active_for_grant = guard
            .keys()
            .filter(|(gid, _)| gid == &plan.grant_id)
            .count();
        if active_for_grant >= MAX_ACTIVE_PLANS_PER_GRANT {
            return Err(McpError::rate_limited(format!(
                "当前授权的未提交计划数量已达上限（{MAX_ACTIVE_PLANS_PER_GRANT} 个），请先提交或等待过期"
            )));
        }
        guard.insert((plan.grant_id.clone(), plan.plan_id.clone()), plan);
        Ok(())
    }

    pub(crate) fn get_plan(&self, grant_id: &str, plan_id: &str) -> McpResult<StoredPlan> {
        let mut guard = self.plans.lock();
        let now = now_unix();
        let Some(plan) = guard
            .get(&(grant_id.to_string(), plan_id.to_string()))
            .cloned()
        else {
            return Err(McpError::not_found(format!(
                "变更计划 {plan_id} 不存在或不属于当前授权"
            )));
        };
        if plan.expires_at <= now {
            guard.remove(&(grant_id.to_string(), plan_id.to_string()));
            return Err(McpError::plan_expired(format!(
                "变更计划 {plan_id} 已过期，请重新生成"
            )));
        }
        Ok(plan)
    }

    pub(crate) fn remove_plan(&self, grant_id: &str, plan_id: &str) {
        self.plans
            .lock()
            .remove(&(grant_id.to_string(), plan_id.to_string()));
    }

    pub(crate) fn claim_plan_commit(
        &self,
        grant_id: &str,
        plan_id: &str,
        op: StoredOperation,
    ) -> Option<StoredOperation> {
        let mut guard = self.operations.lock();
        guard.prune_expired(now_unix());
        if let Some(existing_id) = guard
            .plan_to_op
            .get(&(grant_id.to_string(), plan_id.to_string()))
            && let Some(existing) = guard.by_id.get(existing_id)
        {
            return Some(existing.clone());
        }
        let oid = op.id.clone();
        guard
            .plan_to_op
            .insert((grant_id.to_string(), plan_id.to_string()), oid.clone());
        guard.order.push_back(oid.clone());
        guard.by_id.insert(oid, op);
        None
    }

    pub(crate) fn release_uncommitted_claim(&self, grant_id: &str, plan_id: &str, op_id: &str) {
        let mut guard = self.operations.lock();
        if guard
            .plan_to_op
            .get(&(grant_id.to_string(), plan_id.to_string()))
            .is_some_and(|id| id == op_id)
        {
            guard
                .plan_to_op
                .remove(&(grant_id.to_string(), plan_id.to_string()));
            guard.by_id.remove(op_id);
        }
    }

    pub(crate) fn update_operation(&self, op_id: &str, f: impl FnOnce(&mut StoredOperation)) {
        let mut guard = self.operations.lock();
        if let Some(op) = guard.by_id.get_mut(op_id) {
            f(op);
        }
    }

    pub(crate) fn get_operation_by_plan(
        &self,
        grant_id: &str,
        plan_id: &str,
    ) -> Option<StoredOperation> {
        let guard = self.operations.lock();
        let oid = guard
            .plan_to_op
            .get(&(grant_id.to_string(), plan_id.to_string()))?;
        guard.by_id.get(oid).cloned()
    }

    pub(crate) fn list_operations_for_grant(&self, grant_id: &str) -> Vec<StoredOperation> {
        let guard = self.operations.lock();
        guard
            .order
            .iter()
            .rev()
            .filter_map(|id| guard.by_id.get(id))
            .filter(|op| op.grant_id == grant_id)
            .cloned()
            .collect()
    }

    pub(crate) fn get_operation_for_grant(
        &self,
        grant_id: &str,
        id: &str,
    ) -> Option<StoredOperation> {
        let guard = self.operations.lock();
        guard
            .by_id
            .get(id)
            .filter(|op| op.grant_id == grant_id)
            .cloned()
    }

    pub async fn dispatch_request(
        self: &Arc<Self>,
        service: &AppService,
        req: IpcRequest,
    ) -> IpcResponse {
        let bucket = match req.method.as_str() {
            "tool.plan" => RateBucketKind::Plan,
            "tool.commit" => RateBucketKind::Commit,
            _ => RateBucketKind::Read,
        };
        let grant = match self.grants.authenticate(&req.token, bucket) {
            Ok(g) => g,
            Err(err) => {
                let code = serde_json::to_string(&err.code)
                    .unwrap_or_default()
                    .trim_matches('"')
                    .to_string();
                self.grants
                    .record_audit(None, &req.method, "", false, Some(&code), &err.message);
                return IpcResponse::failure(err);
            }
        };

        let target = req
            .params
            .get("uri")
            .or_else(|| req.params.get("target"))
            .or_else(|| req.params.get("name"))
            .or_else(|| req.params.get("plan_id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        let outcome = match req.method.as_str() {
            "resource.read" | "tool.read" => {
                let uri = req
                    .params
                    .get("uri")
                    .and_then(Value::as_str)
                    .ok_or_else(|| McpError::invalid_request("缺少必填参数 uri"));
                let cursor = req.params.get("cursor").and_then(Value::as_str);
                let limit = req
                    .params
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map(|l| l as usize);
                uri.and_then(|u| read_resource(service, self, &grant, u, cursor, limit))
            }
            "tool.review" => {
                let parsed: std::result::Result<ReviewRequest, _> =
                    serde_json::from_value(req.params);
                match parsed {
                    Ok(r) => run_review(service, self, &grant, r).await,
                    Err(e) => Err(McpError::invalid_request(format!("审查参数无效：{e}"))),
                }
            }
            "tool.plan" => {
                let parsed: std::result::Result<PlanRequest, _> =
                    serde_json::from_value(req.params);
                match parsed {
                    Ok(p) => match create_plan(service, &grant, p).await {
                        Ok(plan) => match self.store_plan(plan.clone()) {
                            Ok(()) => Ok(plan_to_json(&plan)),
                            Err(e) => Err(e),
                        },
                        Err(e) => Err(e),
                    },
                    Err(e) => Err(McpError::invalid_request(format!("规划参数无效：{e}"))),
                }
            }
            "tool.commit" => {
                let parsed: std::result::Result<CommitRequest, _> =
                    serde_json::from_value(req.params);
                match parsed {
                    Ok(c) => commit::run_commit(service, self, &grant, c).await,
                    Err(e) => Err(McpError::invalid_request(format!("提交参数无效：{e}"))),
                }
            }
            "prompt.get" => {
                let name = req
                    .params
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| McpError::invalid_request("缺少必填参数 name"));
                let args = req.params.get("arguments").cloned().unwrap_or(Value::Null);
                name.and_then(|n| render_prompt(service, &grant, n, &args))
            }
            other => Err(McpError::invalid_request(format!(
                "不支持的 MCP 方法：{other}"
            ))),
        };

        match outcome {
            Ok(val) => {
                self.grants
                    .record_audit(Some(&grant), &req.method, &target, true, None, "ok");
                IpcResponse::success(val)
            }
            Err(err) => {
                let code = serde_json::to_string(&err.code)
                    .unwrap_or_default()
                    .trim_matches('"')
                    .to_string();
                self.grants.record_audit(
                    Some(&grant),
                    &req.method,
                    &target,
                    false,
                    Some(&code),
                    &err.message,
                );
                IpcResponse::failure(err)
            }
        }
    }
}
