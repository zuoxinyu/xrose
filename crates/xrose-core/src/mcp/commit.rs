use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use tokio::sync::oneshot;

use super::error::{McpError, McpResult};
use super::grants::GrantRecord;
use super::plan::{PlanOp, apply_changes, verify_plan_preconditions};
use super::resources::operation_envelope;
use super::{McpEngine, OperationStatus, RollbackLeaseView, StoredOperation};
use crate::model::AppModel;
use crate::service::{AppService, ApplyReceipt};
use crate::settings::Settings;
use crate::util::{new_id, now_unix};

const DEFAULT_WAIT_MS: u64 = 2000;
const MAX_WAIT_MS: u64 = 5000;
const MIN_ROLLBACK_TIMEOUT_SECS: u64 = 10;
const MAX_ROLLBACK_TIMEOUT_SECS: u64 = 120;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitRequest {
    pub plan_id: String,
    #[serde(default)]
    pub wait_ms: Option<u64>,
    #[serde(default)]
    pub rollback_timeout_secs: Option<u64>,
    #[serde(default)]
    pub confirm: Option<bool>,
}

pub type RollbackProbeHook = Arc<dyn Fn() -> bool + Send + Sync>;

pub(crate) struct ActiveRollbackLease {
    pub operation_id: String,
    pub grant_id: String,
    pub deadline: i64,
    confirm_tx: Option<oneshot::Sender<()>>,
    cancel_tx: Option<oneshot::Sender<()>>,
}

impl ActiveRollbackLease {
    pub fn confirm(&mut self) -> bool {
        if let Some(tx) = self.confirm_tx.take() {
            let _ = tx.send(());
            true
        } else {
            false
        }
    }

    pub fn cancel(&mut self) {
        if let Some(tx) = self.cancel_tx.take() {
            let _ = tx.send(());
        }
    }
}

pub(crate) async fn run_commit(
    service: &AppService,
    engine: &Arc<McpEngine>,
    grant: &GrantRecord,
    req: CommitRequest,
) -> McpResult<Value> {
    if let Some(wait) = req.wait_ms
        && wait > MAX_WAIT_MS
    {
        return Err(McpError::invalid_request(format!(
            "wait_ms 必须在 0..={MAX_WAIT_MS} 之间"
        )));
    }
    if let Some(timeout) = req.rollback_timeout_secs
        && !(MIN_ROLLBACK_TIMEOUT_SECS..=MAX_ROLLBACK_TIMEOUT_SECS).contains(&timeout)
    {
        return Err(McpError::invalid_request(format!(
            "rollback_timeout_secs 必须在 {MIN_ROLLBACK_TIMEOUT_SECS}..={MAX_ROLLBACK_TIMEOUT_SECS} 之间"
        )));
    }

    // Idempotent retry & lease confirmation: check existing operation for this
    // (grant, plan_id) BEFORE plan expiry so committed receipts remain readable/confirmable for >= 1h.
    if let Some(existing_op) = engine.get_operation_by_plan(&grant.id, &req.plan_id) {
        if req.confirm == Some(true)
            && engine.confirm_rollback_for_operation(&grant.id, &existing_op.id)?
        {
            if let Some(updated) = engine.get_operation_for_grant(&grant.id, &existing_op.id) {
                return Ok(operation_envelope(&updated));
            }
        }
        return Ok(operation_envelope(&existing_op));
    }

    let plan = engine.get_plan(&grant.id, &req.plan_id)?;
    for component in plan.ops.iter().map(PlanOp::required_component) {
        grant.require_component(component)?;
    }
    for scope in &plan.required_scopes {
        grant.require_scope(*scope)?;
    }

    let snap_before = service.snapshot();
    if plan.requires_tun_or_mesh_helper
        && snap_before.platform.helper_supported
        && !snap_before.platform.helper_available
    {
        return Err(McpError::requires_local_setup(
            "开启 TUN 或组网接管前，需先在 Xrose 本机设置中安装并启动提权助手",
        ));
    }

    let op_id = new_id("op");
    let wait_ms = req.wait_ms.unwrap_or(DEFAULT_WAIT_MS);
    let rollback_timeout = req.rollback_timeout_secs.unwrap_or(0);

    // Atomically reserve (grant.id, plan_id) so concurrent duplicate commits run once.
    if let Some(in_flight) = engine.claim_plan_commit(
        &grant.id,
        &plan.plan_id,
        StoredOperation {
            id: op_id.clone(),
            grant_id: grant.id.clone(),
            plan_id: Some(plan.plan_id.clone()),
            summary: plan.summary.clone(),
            phase: OperationStatus::Running,
            persistence: "pending".into(),
            application: "pending".into(),
            saved_revision: None,
            applied_revision: None,
            core_check: "not_run".into(),
            rollback_lease: None,
            message: None,
            created_at: now_unix(),
            finished_at: None,
        },
    ) {
        return Ok(operation_envelope(&in_flight));
    }

    let (pre_model, pre_settings, _) = service.read_model_with_revisions();
    let pre_running = service.is_running();

    if let Some(target_profile_id) = &plan.switches_profile {
        if let Err(err) = verify_plan_preconditions(
            &plan,
            &pre_model,
            &pre_settings,
            &service.revisions(),
            pre_running,
            &service.state_token(),
        ) {
            engine.release_uncommitted_claim(&grant.id, &plan.plan_id, &op_id);
            return Err(err);
        }
        if let Err(err) = service.switch_profile(target_profile_id) {
            let msg = format!("切换配置档失败：{err}");
            engine.update_operation(&op_id, |op| {
                op.phase = OperationStatus::Failed;
                op.persistence = "failed".into();
                op.application = "not_required".into();
                op.message = Some(msg.clone());
                op.finished_at = Some(now_unix());
            });
            engine.remove_plan(&grant.id, &plan.plan_id);
            return Err(McpError::apply_failed(msg));
        }
        let saved_rev = service.revisions().profile_revision_token();
        engine.update_operation(&op_id, |op| {
            op.phase = OperationStatus::Succeeded;
            op.persistence = "saved".into();
            op.application = "applied".into();
            op.saved_revision = Some(saved_rev.clone());
            op.applied_revision = Some(saved_rev);
            op.message = Some(format!("已切换到配置档 {target_profile_id}"));
            op.finished_at = Some(now_unix());
        });
        engine.remove_plan(&grant.id, &plan.plan_id);
        let stored = engine
            .get_operation_for_grant(&grant.id, &op_id)
            .expect("claimed operation present");
        return Ok(operation_envelope(&stored));
    }

    let mut actions = Vec::new();
    let mut need_apply = false;
    let mut profile_dirty = false;
    let mut settings_dirty = false;
    let mut expected_rev = service.revisions();
    let mut saved_global_rev = 0u64;
    let mut post_settings = pre_settings.clone();

    if plan.has_profile_mutations || plan.touches_settings {
        let state_token = service.state_token();
        let tx_res = service.commit_mcp_transaction(&plan, |model, settings, revisions| {
            verify_plan_preconditions(
                &plan,
                model,
                settings,
                revisions,
                pre_running,
                &state_token,
            )?;
            let sim = apply_changes(&plan.ops, model, settings, Some(grant), Some(service))?;
            actions = sim.actions.clone();
            Ok((
                plan.has_profile_mutations || sim.has_profile_mutations,
                plan.touches_settings,
                plan.touched_domains
                    .iter()
                    .chain(sim.touched_domains.iter())
                    .copied()
                    .collect::<Vec<_>>(),
            ))
        });

        match tx_res {
            Ok((p_dirty, s_dirty, rev)) => {
                profile_dirty = p_dirty;
                settings_dirty = s_dirty;
                need_apply = profile_dirty || settings_dirty;
                expected_rev = rev.clone();
                saved_global_rev = rev.global;
                let saved_revision = Some(if profile_dirty {
                    rev.profile_revision_token()
                } else {
                    rev.settings_revision_token()
                });
                post_settings = service.settings();
                engine.update_operation(&op_id, |op| {
                    op.persistence = "saved".into();
                    op.saved_revision = saved_revision;
                });
            }
            Err(err) => {
                engine.release_uncommitted_claim(&grant.id, &plan.plan_id, &op_id);
                return Err(err);
            }
        }
    } else {
        if let Err(err) = verify_plan_preconditions(
            &plan,
            &pre_model,
            &pre_settings,
            &service.revisions(),
            pre_running,
            &service.state_token(),
        ) {
            engine.release_uncommitted_claim(&grant.id, &plan.plan_id, &op_id);
            return Err(err);
        }
        actions = plan
            .ops
            .iter()
            .filter(|op| op.is_runtime_action())
            .cloned()
            .collect();
        engine.update_operation(&op_id, |op| {
            op.persistence = "not_required".into();
        });
    }

    let mut core_watch: Option<(u64, tokio::sync::watch::Receiver<ApplyReceipt>)> = None;
    let mut runtime_messages = Vec::new();
    let mut runtime_dispatched = false;

    for action in &actions {
        match action {
            PlanOp::CoreApply => {
                need_apply = false;
                core_watch = Some(service.trigger_apply_and_subscribe());
            }
            PlanOp::CoreRestart => {
                need_apply = false;
                if service.is_running() {
                    core_watch = Some(service.trigger_apply_and_subscribe());
                } else {
                    core_watch = Some(service.trigger_start_and_subscribe());
                }
            }
            PlanOp::CoreStart => {
                need_apply = false;
                core_watch = Some(service.trigger_start_and_subscribe());
            }
            PlanOp::CoreStop => {
                need_apply = false;
                core_watch = Some(service.trigger_stop_and_subscribe());
            }
            PlanOp::SubscriptionsRefresh { subscription_id } => {
                runtime_dispatched = true;
                if let Some(id) = subscription_id {
                    service.refresh_subscription(id);
                } else {
                    service.refresh_all_subscriptions();
                }
                runtime_messages.push("已触发订阅更新".to_string());
            }
            PlanOp::HealthUrltest { group_id } => {
                runtime_dispatched = true;
                if let Some(gid) = group_id {
                    let targets: Vec<crate::service::HttpTestTarget> = service
                        .model()
                        .group(gid)
                        .map(|g| {
                            g.members
                                .iter()
                                .cloned()
                                .map(crate::service::HttpTestTarget::Node)
                                .collect()
                        })
                        .unwrap_or_default();
                    service.test_http_targets(targets);
                } else {
                    service.test_all_http_latency();
                }
                runtime_messages.push("已触发延迟测速".to_string());
            }
            PlanOp::MeshStart { profile_id } => {
                runtime_dispatched = true;
                service.mesh_connect(profile_id);
                runtime_messages.push(format!("已触发组网连接：{profile_id}"));
            }
            PlanOp::MeshStop { provider } => {
                runtime_dispatched = true;
                service.mesh_disconnect(*provider);
                runtime_messages.push(format!("已断开组网：{:?}", provider));
            }
            _ => {}
        }
    }

    if need_apply && service.is_running() && post_settings.hot_reload {
        core_watch = Some(service.trigger_apply_and_subscribe());
    }

    engine.remove_plan(&grant.id, &plan.plan_id);

    if let Some((target_seq, mut rx)) = core_watch {
        let mut finished_receipt: Option<ApplyReceipt> = None;
        if wait_ms > 0 {
            let deadline = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
            loop {
                let current = rx.borrow().clone();
                if current.seq >= target_seq {
                    finished_receipt = Some(current);
                    break;
                }
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero()
                    || tokio::time::timeout(remaining, rx.changed()).await.is_err()
                {
                    break;
                }
            }
        }

        if let Some(receipt) = finished_receipt {
            finalize_core_receipt(
                service,
                engine,
                &grant.id,
                &op_id,
                saved_global_rev,
                &receipt,
                rollback_timeout,
                pre_model,
                pre_settings,
                expected_rev,
                profile_dirty,
                settings_dirty,
                pre_running,
                &runtime_messages,
            );
        } else {
            // Still running asynchronously: mark running and track completion in background.
            engine.update_operation(&op_id, |op| {
                op.phase = OperationStatus::Running;
                op.application = "pending".into();
                op.message = Some("操作已提交，内核正在应用配置".into());
            });
            let svc = service.clone();
            let eng = engine.clone();
            let gid = grant.id.clone();
            let oid = op_id.clone();
            service.clone().spawn_mcp_task(async move {
                loop {
                    let current = rx.borrow().clone();
                    if current.seq >= target_seq {
                        finalize_core_receipt(
                            &svc,
                            &eng,
                            &gid,
                            &oid,
                            saved_global_rev,
                            &current,
                            rollback_timeout,
                            pre_model,
                            pre_settings,
                            expected_rev,
                            profile_dirty,
                            settings_dirty,
                            pre_running,
                            &runtime_messages,
                        );
                        break;
                    }
                    if rx.changed().await.is_err() {
                        break;
                    }
                }
            });
        }
    } else {
        let application = if runtime_dispatched {
            "applied"
        } else if !service.is_running() {
            if !plan.has_profile_mutations && plan.touches_settings {
                "not_required"
            } else {
                "not_running"
            }
        } else if !post_settings.hot_reload {
            "pending"
        } else {
            "not_required"
        };

        let mut lease_view: Option<RollbackLeaseView> = None;
        let mut final_app = application.to_string();
        if rollback_timeout > 0 {
            if engine.run_immediate_probe() == Some(false) {
                let rollback_err = service
                    .restore_pre_commit_state(
                        pre_model,
                        pre_settings,
                        &expected_rev,
                        profile_dirty,
                        settings_dirty,
                        pre_running,
                        true,
                    )
                    .err();
                engine.update_operation(&op_id, |op| {
                    op.phase = OperationStatus::Failed;
                    op.application = "rolled_back".into();
                    op.message = Some(match rollback_err {
                        Some(err) => format!("提交后连通性探针全部失败：{err}"),
                        None => "提交后连通性探针全部失败，已自动回滚".into(),
                    });
                    op.finished_at = Some(now_unix());
                });
                let stored = engine
                    .get_operation_for_grant(&grant.id, &op_id)
                    .expect("operation present");
                return Ok(operation_envelope(&stored));
            }
            let deadline_unix = now_unix() + rollback_timeout as i64;
            lease_view = Some(RollbackLeaseView {
                status: "active".into(),
                timeout_secs: rollback_timeout,
                expires_at: deadline_unix,
            });
            final_app = "awaiting_confirmation".into();
            arm_rollback_lease(
                service.clone(),
                engine.clone(),
                grant.id.clone(),
                op_id.clone(),
                rollback_timeout,
                deadline_unix,
                pre_model,
                pre_settings,
                expected_rev,
                profile_dirty,
                settings_dirty,
                pre_running,
            );
        }

        engine.update_operation(&op_id, |op| {
            op.phase = OperationStatus::Succeeded;
            op.application = final_app;
            op.applied_revision =
                (application == "applied").then(|| service.revisions().profile_revision_token());
            op.rollback_lease = lease_view;
            op.message = (!runtime_messages.is_empty()).then(|| runtime_messages.join("；"));
            op.finished_at = Some(now_unix());
        });
    }

    let stored = engine
        .get_operation_for_grant(&grant.id, &op_id)
        .expect("claimed operation present");
    Ok(operation_envelope(&stored))
}

#[allow(clippy::too_many_arguments)]
fn finalize_core_receipt(
    service: &AppService,
    engine: &Arc<McpEngine>,
    grant_id: &str,
    op_id: &str,
    saved_global_rev: u64,
    receipt: &ApplyReceipt,
    rollback_timeout: u64,
    pre_model: Arc<AppModel>,
    pre_settings: Arc<Settings>,
    expected_rev: crate::service::ProfileRevisions,
    profile_dirty: bool,
    settings_dirty: bool,
    pre_running: bool,
    extra_messages: &[String],
) {
    let mut msgs = extra_messages.to_vec();
    if let Some(m) = &receipt.message {
        msgs.push(m.clone());
    }
    let core_check = match receipt.core_check_passed {
        Some(true) => "passed",
        Some(false) => "failed",
        None => "not_run",
    };

    if !receipt.ok {
        // NOTE: per docs/MCP.md, saved edits remain on disk on validation/reload failure.
        let app = if receipt.validation_failed {
            "validation_failed"
        } else if receipt.restore_failed {
            "restore_failed"
        } else if receipt.restored || receipt.rolled_back {
            "restored"
        } else {
            "validation_failed"
        };
        engine.update_operation(op_id, |op| {
            op.phase = OperationStatus::Failed;
            op.application = app.into();
            op.core_check = core_check.into();
            op.message = (!msgs.is_empty()).then(|| msgs.join("；"));
            op.finished_at = Some(now_unix());
        });
        return;
    }

    let mut application = if saved_global_rev > 0 && receipt.applied_global_rev > saved_global_rev {
        "coalesced".to_string()
    } else if saved_global_rev > 0
        && receipt.applied_global_rev > 0
        && receipt.applied_global_rev < saved_global_rev
    {
        "superseded".to_string()
    } else {
        "applied".to_string()
    };

    if rollback_timeout > 0 {
        if engine.run_immediate_probe() == Some(false) {
            let rollback_err = service
                .restore_pre_commit_state(
                    pre_model,
                    pre_settings,
                    &expected_rev,
                    profile_dirty,
                    settings_dirty,
                    pre_running,
                    true,
                )
                .err();
            engine.update_operation(op_id, |op| {
                op.phase = OperationStatus::Failed;
                op.application = "rolled_back".into();
                op.core_check = core_check.into();
                op.message = Some(match rollback_err {
                    Some(err) => format!("应用后连通性探针全部失败：{err}"),
                    None => "应用后连通性探针全部失败，已自动回滚".into(),
                });
                op.finished_at = Some(now_unix());
            });
            return;
        }
        let deadline_unix = now_unix() + rollback_timeout as i64;
        arm_rollback_lease(
            service.clone(),
            engine.clone(),
            grant_id.to_string(),
            op_id.to_string(),
            rollback_timeout,
            deadline_unix,
            pre_model,
            pre_settings,
            expected_rev,
            profile_dirty,
            settings_dirty,
            pre_running,
        );
        application = "awaiting_confirmation".into();
        engine.update_operation(op_id, |op| {
            op.phase = OperationStatus::Succeeded;
            op.application = application;
            op.applied_revision = receipt.applied_revision.clone();
            op.core_check = core_check.into();
            op.rollback_lease = Some(RollbackLeaseView {
                status: "active".into(),
                timeout_secs: rollback_timeout,
                expires_at: deadline_unix,
            });
            op.message = (!msgs.is_empty()).then(|| msgs.join("；"));
            op.finished_at = Some(now_unix());
        });
        return;
    }

    engine.update_operation(op_id, |op| {
        op.phase = OperationStatus::Succeeded;
        op.application = application;
        op.applied_revision = receipt.applied_revision.clone();
        op.core_check = core_check.into();
        op.message = (!msgs.is_empty()).then(|| msgs.join("；"));
        op.finished_at = Some(now_unix());
    });
}

#[allow(clippy::too_many_arguments)]
fn arm_rollback_lease(
    service: AppService,
    engine: Arc<McpEngine>,
    grant_id: String,
    operation_id: String,
    timeout_secs: u64,
    deadline: i64,
    pre_model: Arc<AppModel>,
    pre_settings: Arc<Settings>,
    expected_rev: crate::service::ProfileRevisions,
    profile_dirty: bool,
    settings_dirty: bool,
    pre_running: bool,
) {
    let (confirm_tx, confirm_rx) = oneshot::channel::<()>();
    let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
    let lease = ActiveRollbackLease {
        operation_id: operation_id.clone(),
        grant_id,
        deadline,
        confirm_tx: Some(confirm_tx),
        cancel_tx: Some(cancel_tx),
    };
    engine.insert_rollback_lease(lease);

    let sleep_dur = engine.rollback_sleep_duration(timeout_secs);
    service.clone().spawn_mcp_task(async move {
        let should_rollback = tokio::select! {
            _ = confirm_rx => false,
            _ = cancel_rx => false,
            _ = tokio::time::sleep(sleep_dur) => true,
        };
        if !should_rollback {
            engine.remove_rollback_lease(&operation_id);
            return;
        }
        let probe_ok = engine.run_expiry_probe();
        engine.remove_rollback_lease(&operation_id);
        if probe_ok {
            engine.update_operation(&operation_id, |op| {
                op.phase = OperationStatus::Succeeded;
                op.application = "applied".into();
                op.rollback_lease = Some(RollbackLeaseView {
                    status: "probe_confirmed".into(),
                    timeout_secs,
                    expires_at: deadline,
                });
                op.message = Some("回滚租约到期且连通性探针通过，已保留新配置".into());
                op.finished_at = Some(now_unix());
            });
        } else {
            let rollback_err = service
                .restore_pre_commit_state(
                    pre_model,
                    pre_settings,
                    &expected_rev,
                    profile_dirty,
                    settings_dirty,
                    pre_running,
                    true,
                )
                .err();
            engine.update_operation(&operation_id, |op| {
                op.phase = OperationStatus::Failed;
                op.application = "rolled_back".into();
                op.rollback_lease = Some(RollbackLeaseView {
                    status: "rolled_back".into(),
                    timeout_secs,
                    expires_at: deadline,
                });
                op.message = Some(match rollback_err {
                    Some(err) => format!("回滚租约到期未确认：{err}"),
                    None => "回滚租约到期未确认，已自动回滚到提交前配置".into(),
                });
                op.finished_at = Some(now_unix());
            });
        }
    });
}
