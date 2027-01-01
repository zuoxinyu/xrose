//! Restore only networks requested in this app session after their worker is lost.
use super::{AppService, OpGuard, OpKind};
use crate::{
    Result,
    core::LogStream,
    mesh::{
        MeshPhase, MeshProfile, MeshProvider, MeshRuntimeView, MeshSnapshot,
        coexist::CoexistencePlan,
    },
    settings::LogLevel,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

const FIRST_RETRY: Duration = Duration::from_secs(3);
const MAX_RETRY: Duration = Duration::from_secs(60);

struct Target {
    id: String,
    due: Instant,
    delay: Duration,
}

#[derive(Default)]
pub(super) struct ReconnectState {
    targets: BTreeMap<MeshProvider, Target>,
    prune_deadline: Option<Instant>,
    closed: bool,
}

// A retained plan may only defer removals. New route or DNS exclusions must
// take effect immediately, even if another worker is also being restarted.
fn covers(old: &CoexistencePlan, next: &CoexistencePlan) -> bool {
    (!next.active || old.active)
        && (next.transport_process.is_none() || old.transport_process == next.transport_process)
        && next.routes.iter().all(|r| old.routes.contains(r))
        && next.dns.iter().all(|d| old.dns.contains(d))
}

pub(super) fn unprotected(old: &CoexistencePlan, state: &MeshRuntimeView) -> bool {
    !matches!(
        state.phase,
        MeshPhase::Failed | MeshPhase::Disconnected | MeshPhase::Stopping
    ) && !crate::mesh::coexist::plan(std::slice::from_ref(state), &[])
        .is_ok_and(|one| covers(old, &one))
}

#[derive(PartialEq, Eq)]
enum Connection {
    Cancelled,
    Live(MeshPhase),
    Missing,
}

fn connection(mesh: &MeshSnapshot, provider: MeshProvider, id: &str) -> Connection {
    if !mesh
        .profiles
        .iter()
        .any(|p| p.id == id && p.provider == provider && p.auto_reconnect)
    {
        return Connection::Cancelled;
    }
    match mesh.networks.iter().find(|n| n.provider == provider) {
        Some(n) if n.profile_id == id && n.user_stopped => Connection::Cancelled,
        Some(n) if !matches!(n.phase, MeshPhase::Failed | MeshPhase::Disconnected) => {
            if n.profile_id == id {
                Connection::Live(n.phase)
            } else {
                Connection::Cancelled
            }
        }
        _ => Connection::Missing,
    }
}

impl ReconnectState {
    pub(super) fn plan_failed(&mut self) {
        // A failed pruning transaction must not permanently monopolize every
        // monitor tick. Allow reconnects under the old plan before the next prune.
        self.prune_deadline = None;
    }

    pub(super) fn coalesce(
        &mut self,
        mesh: &MeshSnapshot,
        previous: &CoexistencePlan,
        plan: &CoexistencePlan,
        now: Instant,
    ) -> bool {
        if previous == plan || !covers(previous, plan) || self.pending(mesh).is_empty() {
            self.prune_deadline = None;
            return false;
        }
        now < *self
            .prune_deadline
            .get_or_insert(now + Duration::from_secs(8))
    }

    pub(super) fn remember(&mut self, provider: MeshProvider, id: &str, enabled: bool) {
        self.targets.remove(&provider);
        if enabled && !self.closed {
            self.targets.insert(
                provider,
                Target {
                    id: id.to_owned(),
                    due: Instant::now(),
                    delay: FIRST_RETRY,
                },
            );
        }
    }

    pub(super) fn supersede(&mut self, mesh: &MeshSnapshot, provider: MeshProvider, id: &str) {
        if self
            .targets
            .get(&provider)
            .is_some_and(|t| t.id != id && connection(mesh, provider, &t.id) == Connection::Missing)
        {
            self.targets.remove(&provider);
        }
    }

    pub(super) fn forget(&mut self, id: &str) {
        self.targets.retain(|_, target| target.id != id);
    }

    pub(super) fn forget_provider(&mut self, provider: MeshProvider) {
        self.targets.remove(&provider);
    }

    pub(super) fn close(&mut self) {
        self.closed = true;
        self.targets.clear();
    }

    pub(super) fn pending(&self, mesh: &MeshSnapshot) -> BTreeSet<String> {
        self.targets
            .iter()
            .filter(|(provider, t)| connection(mesh, **provider, &t.id) == Connection::Missing)
            .map(|(_, t)| t.id.clone())
            .collect()
    }

    fn next(&mut self, mesh: &MeshSnapshot, now: Instant) -> Option<(MeshProvider, String)> {
        self.targets.retain(
            |provider, target| match connection(mesh, *provider, &target.id) {
                Connection::Cancelled => false,
                Connection::Live(MeshPhase::Connected) if now >= target.due => {
                    target.delay = FIRST_RETRY;
                    true
                }
                _ => true,
            },
        );
        self.targets
            .iter()
            .filter(|(provider, t)| {
                t.due <= now && connection(mesh, **provider, &t.id) == Connection::Missing
            })
            .min_by_key(|(_, t)| t.due)
            .map(|(provider, t)| (*provider, t.id.clone()))
    }

    pub(super) fn defer(&mut self, provider: MeshProvider, id: &str, now: Instant) {
        if let Some(target) = self.targets.get_mut(&provider).filter(|t| t.id == id) {
            if target.due > now {
                return;
            }
            target.due = now + target.delay;
            target.delay = (target.delay * 2).min(MAX_RETRY);
        }
    }
}

// Keep only state transitions and fixed categories. Worker errors may include
// private interface names, addresses, or control-plane details.
#[derive(Default)]
pub(super) struct Observations {
    states: BTreeMap<MeshProvider, (MeshPhase, Option<&'static str>)>,
    unconfirmed: bool,
}

fn diagnosis(view: &MeshRuntimeView) -> Option<&'static str> {
    let error = view.error.as_deref()?;
    Some(if error.starts_with("系统组网域名解析未启用") {
        "系统组网域名解析未启用"
    } else if error.contains("默认路由变化") {
        "默认路由变化"
    } else if error.contains("DNS 变化") {
        "系统 DNS 变化"
    } else if error.contains("超时") {
        "操作超时"
    } else if error.contains("冲突") {
        "网段或域名冲突"
    } else if error.contains("提权助手") {
        "提权助手通信失败"
    } else if error.contains("工作进程已退出") {
        "工作进程退出"
    } else {
        "组网后端报告异常"
    })
}

impl AppService {
    pub(super) async fn pause_mesh_worker(&self, state: &MeshRuntimeView, error: &crate::Error) {
        self.inner.mesh.with_connection_errors_mut(|errors| {
            errors.insert(state.profile_id.clone(), error.to_string());
        });
        self.inner.mesh.with_reconnect(|reconnect| {
            reconnect.defer(state.provider, &state.profile_id, Instant::now());
        });
        self.logs().push(
            LogStream::App,
            LogLevel::Warn,
            format!(
                "{} 组网保护规则未能应用，暂停连接并保留重连设置",
                state.provider.label()
            ),
        );
        if self
            .inner
            .mesh
            .controller()
            .disconnect(state.provider)
            .await
            .is_err()
        {
            self.logs().push(
                LogStream::App,
                LogLevel::Error,
                "无法确认组网已停止，请检查提权助手",
            );
        }
    }

    pub(super) async fn poll_mesh_recovery(&self, observations: &mut Observations) -> Result<()> {
        let mesh = self.inner.mesh.controller();
        let result = if observations.unconfirmed {
            mesh.poll_status().await
        } else {
            mesh.refresh().await
        };
        observations.unconfirmed = result.is_err();
        if observations.unconfirmed {
            return Err(crate::Error::other(
                "暂时无法确认组网状态，已保留现有代理配置，正在等待提权助手",
            ));
        }
        let snapshot = mesh.snapshot();
        observations
            .states
            .retain(|p, _| snapshot.networks.iter().any(|n| n.provider == *p));
        for view in &snapshot.networks {
            let entry = (view.phase, diagnosis(view));
            let old = observations.states.insert(view.provider, entry);
            if old == Some(entry) {
                continue;
            }
            let label = view.provider.label();
            if view.user_stopped {
                self.cancel_mesh_reconnect(&view.profile_id);
            } else if let Some(reason) = entry.1 {
                self.logs().push(
                    LogStream::App,
                    LogLevel::Warn,
                    format!("{label} 组网状态变化：{reason}"),
                );
            } else if view.phase == MeshPhase::Connected {
                self.logs().push(
                    LogStream::App,
                    LogLevel::Info,
                    format!("{label} 组网已连接，未报告错误"),
                );
            }
        }
        self.reconcile_mesh_inner(true).await
    }

    pub fn cancel_mesh_reconnect(&self, id: &str) {
        self.inner.mesh.with_reconnect(|r| r.forget(id));
        if self
            .model()
            .mesh_mode
            .target
            .as_ref()
            .is_some_and(|t| t.profile_id == id)
        {
            self.inner.mesh.set_takeover_requested(false);
        }
        self.logs()
            .push(LogStream::App, LogLevel::Info, "已取消指定组网的自动重连");
        self.inner
            .mesh
            .with_connection_errors_mut(|errors| errors.remove(id));
        self.publish_mesh_view();
    }

    /// Called after polling, with the mesh operation lock held. Slow starts run off the monitor.
    pub(super) fn schedule_mesh_reconnect(&self) {
        if self.inner.mesh.with_reconnect(|r| r.targets.is_empty()) {
            return;
        }
        let mesh = self.inner.mesh.controller().snapshot();
        let Some((provider, id)) = self
            .inner
            .mesh
            .with_reconnect(|r| r.next(&mesh, Instant::now()))
        else {
            return;
        };
        let helper = self.helper_status();
        if !helper.running || helper.needs_update {
            return;
        }
        let Some(op) = self.inner.shell.ops().try_acquire_blocked(
            &[OpKind::Mesh],
            &[
                OpKind::Helper,
                OpKind::Core,
                OpKind::Power,
                OpKind::MeshExit,
            ],
        ) else {
            return;
        };
        let service = self.clone();
        self.spawn(async move {
            let _op = op;
            let _operation = service.inner.mesh.controller().operation.lock().await;
            let result = service.retry_mesh_connection(&_op, provider, &id).await;
            let retry = service.inner.mesh.with_reconnect(|state| {
                let now = Instant::now();
                state.defer(provider, &id, now);
                state
                    .targets
                    .get(&provider)
                    .filter(|t| t.id == id)
                    .map(|t| t.due.saturating_duration_since(now).as_secs().max(1))
            });
            if let (Err(error), Some(delay)) = (result, retry) {
                service.logs().push(
                    LogStream::App,
                    LogLevel::Warn,
                    format!("{} 组网重连失败，{delay} 秒后重试", provider.label()),
                );
                service.inner.mesh.with_connection_errors_mut(|errors| {
                    errors.insert(id, error.to_string());
                });
            }
            service.publish_mesh_view();
            drop(_op);
        });
    }

    async fn retry_mesh_connection(
        &self,
        op: &OpGuard,
        provider: MeshProvider,
        id: &str,
    ) -> Result<()> {
        // A missed status response can leave a healthy worker behind. Confirm before starting.
        let Some(_helper) = self.inner.system.try_lock_helper() else {
            return Ok(());
        };
        self.inner
            .mesh
            .controller()
            .poll_status()
            .await
            .map_err(|_| crate::Error::other("暂时无法获取组网状态，提权助手就绪后将自动重试"))?;
        let mesh = self.inner.mesh.controller().snapshot();
        if !self
            .inner
            .mesh
            .with_reconnect(|r| r.pending(&mesh).contains(id))
        {
            if mesh
                .networks
                .iter()
                .any(|n| n.profile_id == id && n.phase == MeshPhase::Connected)
            {
                self.inner
                    .mesh
                    .with_connection_errors_mut(|errors| errors.remove(id));
            }
            return Ok(());
        }
        if self
            .inner
            .network_recovering
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Ok(());
        }
        self.logs().push(
            LogStream::App,
            LogLevel::Info,
            format!("正在自动恢复 {} 组网连接", provider.label()),
        );
        self.start_mesh_worker(op, self.inner.mesh.controller().profile(id)?, true)
            .await?;
        if !self.inner.mesh.with_reconnect(|r| {
            r.targets
                .get(&provider)
                .is_some_and(|target| target.id == id)
        }) {
            self.inner.mesh.controller().disconnect(provider).await?;
            return self.reconcile_mesh().await;
        }
        self.inner
            .mesh
            .with_connection_errors_mut(|errors| errors.remove(id));
        self.inner.core.logs().push(
            LogStream::App,
            LogLevel::Info,
            format!("已重新启动 {} 组网连接", provider.label()),
        );
        Ok(())
    }

    pub(super) fn mesh_transport_process(&self) -> Option<String> {
        let helper = self
            .inner
            .mesh
            .controller()
            .helper_executable()
            .or_else(|| self.helper_status().executable);
        let current = std::env::current_exe().ok();
        crate::mesh::coexist::dedicated_transport_process(helper.as_deref(), current.as_deref())
    }

    pub(super) async fn connect_mesh_worker(
        &self,
        op: &OpGuard,
        profile: MeshProfile,
    ) -> Result<()> {
        self.start_mesh_worker(op, profile, false).await
    }

    async fn start_mesh_worker(
        &self,
        op: &OpGuard,
        mut profile: MeshProfile,
        automatic: bool,
    ) -> Result<()> {
        self.prepare_exit_gateway(op, &profile).await?;
        if self.model().work_mode == crate::model::WorkMode::Mesh {
            if let Some(target) = self
                .model()
                .mesh_mode
                .target
                .as_ref()
                .filter(|t| t.profile_id == profile.id)
            {
                profile.exit_node = target.address.clone();
            }
        }
        let profile_id = profile.id.clone();
        let mut preflight = self.inner.core.mesh_plan();
        preflight.active = true;
        preflight.transport_process = self.mesh_transport_process();
        if let Err(error) = self.apply_mesh_plan(preflight).await {
            self.stop_exit_gateway(&profile_id).await;
            return Err(error);
        }
        if let Err(error) = self
            .inner
            .mesh
            .controller()
            .start_profile(profile, &self.resource_network(), None)
            .await
        {
            self.stop_exit_gateway(&profile_id).await;
            let _ = self.reconcile_mesh_inner(automatic).await;
            return Err(error);
        }
        self.reconcile_mesh_inner(automatic).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::{MeshProfile, MeshRuntimeView};

    fn network(provider: MeshProvider, auto_reconnect: bool) -> MeshProfile {
        MeshProfile {
            provider,
            auto_reconnect,
            ..Default::default()
        }
    }

    fn worker(profile: &MeshProfile, phase: MeshPhase) -> MeshRuntimeView {
        MeshRuntimeView {
            profile_id: profile.id.clone(),
            provider: profile.provider,
            phase,
            ..Default::default()
        }
    }

    #[test]
    fn temporary_worker_loss_keeps_only_old_protections_for_a_bounded_window() {
        use crate::mesh::coexist::{MeshDns, plan};
        let p = network(MeshProvider::Tailscale, true);
        let mut state = ReconnectState::default();
        state.remember(p.provider, &p.id, true);
        let connected = worker(&p, MeshPhase::Connected);
        let old = plan(&[connected], &[]).unwrap();
        let mut mesh = MeshSnapshot {
            profiles: vec![p.summary()],
            networks: vec![worker(&p, MeshPhase::Failed)],
            ..Default::default()
        };
        let next = plan(&mesh.networks, &[]).unwrap();
        let now = Instant::now();
        assert!(state.coalesce(&mesh, &old, &next, now));
        assert!(!state.coalesce(&mesh, &old, &next, now + Duration::from_secs(8)));
        state.plan_failed();
        assert!(state.coalesce(&mesh, &old, &next, now + Duration::from_secs(9)));
        assert_eq!(
            state.next(&mesh, now + Duration::from_secs(9)),
            Some((p.provider, p.id))
        );
        let mut extra = old.clone();
        extra.dns.push(MeshDns {
            suffix: "mesh.example".into(),
            address: "127.0.0.1".into(),
        });
        assert!(!state.coalesce(&mesh, &old, &extra, now));
        mesh.networks[0].user_stopped = true;
        assert!(!state.coalesce(&mesh, &old, &next, now));
    }

    #[test]
    fn plan_failure_pauses_only_uncovered_worker_and_keeps_both_intents() {
        let a = network(MeshProvider::EasyTier, true);
        let b = network(MeshProvider::Tailscale, true);
        let mut first = worker(&a, MeshPhase::Connected);
        first.interface = "mesh-a".into();
        first.routes.push("192.0.2.0/24".into());
        let mut second = worker(&b, MeshPhase::Connected);
        second.interface = "mesh-b".into();
        second.routes.push("198.51.100.0/24".into());
        let old = crate::mesh::coexist::plan(std::slice::from_ref(&first), &[]).unwrap();
        assert!(!unprotected(&old, &first));
        assert!(unprotected(&old, &second));
        let mut recovery = ReconnectState::default();
        for profile in [&a, &b] {
            recovery.remember(profile.provider, &profile.id, true);
        }
        let now = Instant::now();
        let mut mesh = MeshSnapshot {
            profiles: vec![a.summary(), b.summary()],
            networks: vec![first],
            ..Default::default()
        };
        recovery.defer(b.provider, &b.id, now);
        assert!(recovery.next(&mesh, now).is_none());
        assert_eq!(
            recovery.next(&mesh, now + FIRST_RETRY),
            Some((b.provider, b.id.clone()))
        );
        mesh.networks.clear();
        assert_eq!(recovery.pending(&mesh).len(), 2);
    }

    #[test]
    fn diagnostics_never_copy_worker_details() {
        let mut state = MeshRuntimeView::default();
        for (raw, safe) in [
            ("检测到默认路由变化（移除接口：test）", "默认路由变化"),
            ("系统组网域名解析未启用：detail", "系统组网域名解析未启用"),
            ("unknown.example", "组网后端报告异常"),
        ] {
            state.error = Some(raw.into());
            assert_eq!(diagnosis(&state), Some(safe));
        }
    }

    #[test]
    fn recovers_only_requested_profiles_and_rechecks_surviving_workers() {
        let a = network(MeshProvider::EasyTier, true);
        let b = network(MeshProvider::Tailscale, true);
        let mut mesh = MeshSnapshot {
            profiles: vec![a.summary(), b.summary()],
            networks: vec![
                worker(&a, MeshPhase::Connected),
                worker(&b, MeshPhase::NeedsLogin),
            ],
            ..Default::default()
        };
        let mut recovery = ReconnectState::default();
        recovery.remember(a.provider, &a.id, true);
        recovery.remember(b.provider, &b.id, true);
        let now = Instant::now();
        assert!(recovery.next(&mesh, now).is_none());
        mesh.networks.clear();
        let (first, id) = recovery.next(&mesh, now).unwrap();
        recovery.defer(first, &id, now);
        let (second, _) = recovery.next(&mesh, now).unwrap();
        assert_ne!(first, second);
        for phase in [
            MeshPhase::Starting,
            MeshPhase::NeedsApproval,
            MeshPhase::NeedsLogin,
            MeshPhase::Connected,
            MeshPhase::Stopping,
        ] {
            mesh.networks = vec![worker(&a, phase), worker(&b, phase)];
            assert!(recovery.pending(&mesh).is_empty());
        }
        mesh.networks = vec![
            worker(&a, MeshPhase::Failed),
            worker(&b, MeshPhase::Disconnected),
        ];
        assert_eq!(recovery.pending(&mesh).len(), 2);
        mesh.networks[0].user_stopped = true;
        mesh.profiles.retain(|p| p.id != b.id);
        assert!(recovery.next(&mesh, now).is_none());
        mesh.networks.clear();
        assert!(recovery.next(&mesh, now + MAX_RETRY).is_none());
    }

    #[test]
    fn retries_back_off_and_stop_after_cancellation_opt_out_or_shutdown() {
        let p = network(MeshProvider::EasyTier, true);
        let mut mesh = MeshSnapshot {
            profiles: vec![p.summary()],
            ..Default::default()
        };
        let mut recovery = ReconnectState::default();
        recovery.remember(p.provider, &p.id, true);
        let mut now = Instant::now();
        for seconds in [3, 6, 12, 24, 48, 60, 60] {
            assert!(recovery.next(&mesh, now).is_some());
            recovery.defer(p.provider, &p.id, now);
            now += Duration::from_secs(seconds);
            assert!(
                recovery
                    .next(&mesh, now - Duration::from_millis(1))
                    .is_none()
            );
        }
        recovery.forget(&p.id);
        assert!(recovery.next(&mesh, now).is_none());
        recovery.remember(p.provider, &p.id, true);
        mesh.profiles[0].auto_reconnect = false;
        assert!(recovery.next(&mesh, now).is_none());
        mesh.profiles[0].auto_reconnect = true;
        assert!(recovery.next(&mesh, now).is_none());
        recovery.remember(p.provider, &p.id, true);
        recovery.supersede(&mesh, p.provider, "another-profile");
        assert!(recovery.next(&mesh, now).is_none());
        recovery.close();
        recovery.remember(p.provider, &p.id, true);
        assert!(recovery.next(&mesh, now).is_none());
    }
}
