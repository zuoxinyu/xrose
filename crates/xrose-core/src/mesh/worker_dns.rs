//! Serialize journaled split-DNS changes without blocking the worker monitor.
use super::{Bootstrap, MeshPhase, MeshRuntimeView};
use crate::{Error, Result, mesh::platform};
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const FIRST_RETRY: Duration = Duration::from_secs(4);
const MAX_RETRY: Duration = Duration::from_secs(60);

#[derive(Clone, PartialEq, Eq)]
struct Target {
    interface: String,
    suffix: String,
    address: String,
}

impl Target {
    fn from_state(state: &MeshRuntimeView) -> Option<Self> {
        if state.phase != MeshPhase::Connected {
            return None;
        }
        Some(Self {
            suffix: state.dns_suffix.clone()?,
            address: state.dns_address.clone()?,
            interface: state.interface.clone(),
        })
    }
}

struct Pending {
    cancel: CancellationToken,
    // Installation failures degrade to a warning. Cleanup failures remain fatal.
    task: JoinHandle<Result<Option<String>>>,
}

#[derive(Default)]
pub(super) struct DnsRules {
    target: Option<Target>,
    pending: Option<Pending>,
    due: Option<Instant>,
    delay: Duration,
    warning: Option<String>,
}

impl DnsRules {
    pub(super) fn busy(&self) -> bool {
        self.pending.is_some()
    }

    // Notifications can invalidate an in-flight write but never initiate one.
    pub(super) fn observe(&mut self, state: &mut MeshRuntimeView) {
        let target = Target::from_state(state);
        if target != self.target {
            if let Some(op) = &self.pending {
                op.cancel.cancel();
            }
            self.target = target;
            self.due = Some(Instant::now());
            self.delay = FIRST_RETRY;
            if state.error == self.warning {
                state.error = None;
            }
            self.warning = None;
        }
        if state.error.is_none() {
            state.error.clone_from(&self.warning);
        }
    }

    fn ready(&self, now: Instant) -> bool {
        !self.busy() && self.due.is_some_and(|due| now >= due)
    }

    // Only the periodic, fully route-checked snapshot can authorize a write.
    pub(super) fn reconcile(
        &mut self,
        state: &mut MeshRuntimeView,
        boot: &Bootstrap,
        stopping: &CancellationToken,
    ) {
        self.observe(state);
        if !self.ready(Instant::now()) || stopping.is_cancelled() {
            return;
        }
        self.due = None;
        let directory = boot.directory.clone();
        let id = boot.profile.id.clone();
        let target = self.target.clone();
        let cancel = stopping.child_token();
        let token = cancel.clone();
        let task = tokio::task::spawn_blocking(move || {
            platform::cleanup_dns(&directory)?;
            let Some(target) = target else {
                return Ok(None);
            };
            let result = platform::set_dns_with_cancel(
                &directory,
                &id,
                &target.interface,
                &target.suffix,
                &target.address,
                Some(&token),
            );
            if result.is_err() || token.is_cancelled() {
                platform::cleanup_dns(&directory)?;
            }
            Ok(result.err().map(|error| {
                format!("系统组网域名解析未启用：{error}；将自动重试，可继续通过 IP 或应用代理访问")
            }))
        });
        self.pending = Some(Pending { cancel, task });
    }

    // Keep the handle until it resolves: select! can drop this future on any tick.
    pub(super) async fn complete(&mut self, state: &mut MeshRuntimeView) -> Result<()> {
        let Some(op) = &mut self.pending else {
            return Ok(());
        };
        let result = (&mut op.task).await;
        let cancelled = op.cancel.is_cancelled();
        self.pending = None;
        let warning = result.map_err(|_| Error::other("组网域名解析任务异常"))??;
        if !cancelled {
            self.record(state, warning, Instant::now());
        }
        Ok(())
    }

    fn record(&mut self, state: &mut MeshRuntimeView, warning: Option<String>, now: Instant) {
        if warning.is_some() {
            self.due = Some(now + self.delay);
            self.delay = (self.delay * 2).min(MAX_RETRY);
        } else {
            self.due = None;
        }
        // Never replace a backend error or clear it on DNS recovery.
        if state.error.is_none() || state.error == self.warning {
            state.error.clone_from(&warning);
        }
        self.warning = warning;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected() -> MeshRuntimeView {
        MeshRuntimeView {
            phase: MeshPhase::Connected,
            interface: "xrose-mesh-test".into(),
            dns_suffix: Some("mesh.example".into()),
            dns_address: Some("127.0.0.153".into()),
            ..Default::default()
        }
    }

    #[test]
    fn same_target_retries_with_capped_backoff_until_success() {
        let mut dns = DnsRules::default();
        let mut state = connected();
        dns.observe(&mut state);
        let mut now = Instant::now();
        for delay in [4, 8, 16, 32, 60, 60] {
            assert!(dns.ready(now));
            dns.record(&mut state, Some("timeout".into()), now);
            state = connected();
            dns.observe(&mut state);
            assert_eq!(state.error.as_deref(), Some("timeout"));
            now += Duration::from_secs(delay);
            assert!(!dns.ready(now - Duration::from_millis(1)));
        }
        assert!(dns.ready(now));
        dns.record(&mut state, None, now);
        assert!(state.error.is_none());
        dns.observe(&mut state);
        assert!(!dns.ready(now + MAX_RETRY));
    }

    #[test]
    fn new_target_resets_backoff_and_disconnect_requests_cleanup() {
        let mut dns = DnsRules::default();
        let mut state = connected();
        dns.observe(&mut state);
        for change in 0..4 {
            dns.record(&mut state, Some("timeout".into()), Instant::now());
            match change {
                0 => state.dns_address = Some("127.0.0.154".into()),
                1 => state.interface.push_str("-2"),
                2 => state.dns_suffix = Some("new.example".into()),
                _ => state.phase = MeshPhase::Disconnected,
            }
            dns.observe(&mut state);
            assert!(state.error.is_none());
            assert!(dns.ready(Instant::now()));
            assert_eq!(dns.delay, FIRST_RETRY);
        }
        assert!(dns.target.is_none());
        dns.record(&mut state, None, Instant::now());
        dns.observe(&mut state);
        assert!(!dns.ready(Instant::now()));
    }

    #[test]
    fn backend_error_takes_precedence_even_after_recovery() {
        let mut dns = DnsRules::default();
        let mut state = connected();
        state.error = Some("backend".into());
        dns.observe(&mut state);
        dns.record(&mut state, Some("timeout".into()), Instant::now());
        assert_eq!(state.error.as_deref(), Some("backend"));
        dns.record(&mut state, None, Instant::now());
        assert_eq!(state.error.as_deref(), Some("backend"));
    }

    #[tokio::test]
    async fn superseded_write_must_finish_before_replacement_and_cannot_set_warning() {
        let mut dns = DnsRules::default();
        let mut state = connected();
        dns.observe(&mut state);
        let cancel = CancellationToken::new();
        let writer = cancel.clone();
        dns.pending = Some(Pending {
            cancel,
            task: tokio::spawn(async move {
                writer.cancelled().await;
                Ok(Some("obsolete".into()))
            }),
        });
        assert!(futures_util::poll!(Box::pin(dns.complete(&mut state))).is_pending());
        state.dns_suffix = None;
        dns.observe(&mut state);
        assert!(dns.pending.as_ref().unwrap().cancel.is_cancelled());
        assert!(!dns.ready(Instant::now()));
        dns.complete(&mut state).await.unwrap();
        assert!(state.error.is_none());
        assert!(dns.ready(Instant::now()));
    }
}
