//! Session-only recovery for a requested proxy, independent of child crash retries.
use super::*;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    // The initial launch passed preparation but the child never became ready.
    Launch,
    // A transaction interrupted an already verified configuration.
    Applied,
}

#[derive(Default)]
pub(super) struct CoreRecovery {
    target: Option<Target>,
    due: Option<Instant>,
    attempts: u32,
    stop_pending: bool,
}

impl CoreRecovery {
    pub(super) fn note_start(&mut self, applied: bool) {
        if !self.stop_pending {
            self.target = Some(if applied {
                Target::Applied
            } else {
                Target::Launch
            });
        }
    }

    pub(super) fn stop_pending(&self) -> bool {
        self.stop_pending
    }

    pub(super) fn cancel(&mut self, busy: bool) {
        *self = Self {
            stop_pending: busy,
            ..Self::default()
        };
    }

    pub(super) fn pending(&self) -> bool {
        self.due.is_some()
    }

    fn claim(&mut self, state: &ProcessState, now: Instant, limit: u32) -> Option<Target> {
        let target = self.target?;
        if state.phase.is_alive() {
            if state.phase == ProcessPhase::Running {
                self.due = None;
                self.attempts = 0;
            }
            return None;
        }
        // A crashed child already consumes the supervisor watchdog budget. Never
        // restart a second crash loop when that budget has been exhausted.
        if self.attempts.saturating_add(state.restarts) >= limit {
            self.cancel(false);
            return None;
        }
        let delay = Duration::from_secs((3_u64 << self.attempts.min(5)).min(60));
        if now < *self.due.get_or_insert(now + delay) {
            return None;
        }
        self.attempts += 1;
        self.due = None;
        Some(target)
    }
}

impl AppService {
    /// Use the last applied model after a failed transaction, not pending edits.
    /// For a first launch there is no verified model to restore.
    async fn recover_proxy(&self, op: &OpGuard, target: Target) -> Result<()> {
        if target == Target::Launch {
            return match self.start_core_task(op).await {
                Ok((true, _, _)) => Ok(()),
                Ok(_) => Err(Error::config("代理配置未通过校验")),
                Err(_) => Err(Error::process("代理重新启动失败")),
            };
        }
        let (model, settings, _) = self
            .inner
            .engine
            .core()
            .statistics_context()
            .ok_or_else(|| Error::config("没有可恢复的代理配置"))?;
        if model.work_mode == WorkMode::Mesh {
            return Err(Error::config("组网出口需要单独恢复"));
        }
        self.check_exit_gateway_tun_conflict(&model, &settings)
            .await?;
        let outcome = self
            .inner
            .engine
            .core()
            .start(op, &model, &settings, settings.core)
            .await?;
        if !self.record_outcome(&outcome) || !outcome.started {
            return Err(Error::config("原代理配置校验失败"));
        }
        self.reset_runtime_telemetry();
        self.sync_vpn_monitor();
        self.reapply_system_proxy();
        Ok(())
    }

    pub(super) fn schedule_proxy_recovery(&self) {
        let cfg = self.config_state();
        if self.inner.shutting_down.load(Ordering::Acquire)
            || self.inner.engine.is_network_recovering()
            || cfg.model.work_mode == WorkMode::Mesh
        {
            return;
        }
        let settings = &cfg.settings;
        let limit = if settings.watchdog {
            settings.watchdog_max_retries
        } else {
            0
        };
        let Some((op, (target, attempt))) = self.inner.shell.ops().try_acquire_if(
            &[OpKind::Core],
            &[
                OpKind::Helper,
                OpKind::Mesh,
                OpKind::MeshExit,
                OpKind::Power,
            ],
            || {
                let state = self.process_state();
                self.inner.engine.with_recovery(|intent| {
                    if intent.target.is_none() {
                        return None;
                    }
                    let target = intent.claim(&state, Instant::now(), limit)?;
                    Some((target, intent.attempts))
                })
            },
        ) else {
            return;
        };
        let service = self.clone();
        self.spawn(async move {
            let _op = op;
            if service.inner.shutting_down.load(Ordering::Acquire)
                || service
                    .inner
                    .engine
                    .with_recovery(|intent| intent.target.is_none())
                || service.model().work_mode == WorkMode::Mesh
            {
                return;
            }
            service.logs().push(
                LogStream::App,
                LogLevel::Info,
                format!("自动恢复主代理（第 {attempt}/{limit} 次）"),
            );
            let result = service.recover_proxy(&_op, target).await;
            let cancelled = service
                .inner
                .engine
                .with_recovery(|intent| intent.target.is_none());
            if !cancelled {
                service.inner.engine.set_last_start_failed(result.is_err());
                match result {
                    Ok(()) => {
                        service.inner.engine.bump_core_generation();
                        service
                            .logs()
                            .push(LogStream::App, LogLevel::Info, "主代理恢复启动完成");
                        #[cfg(windows)]
                        if target == Target::Launch {
                            service.resume_startup_proxy();
                        }
                    }
                    Err(error) => {
                        let terminal = matches!(
                            error,
                            Error::Config(_) | Error::Binary(_) | Error::Unsupported(_)
                        ) || attempt >= limit;
                        if terminal {
                            service
                                .inner
                                .engine
                                .with_recovery(|intent| intent.cancel(false));
                            service.notify(
                                ToastLevel::Error,
                                "主代理自动恢复失败，请检查内核和配置后重新启动",
                            );
                        } else {
                            service.logs().push(
                                LogStream::App,
                                LogLevel::Warn,
                                "主代理未就绪，将延迟重试",
                            );
                        }
                    }
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_replacement_restores_applied_config_with_bounded_delays() {
        let mut intent = CoreRecovery::default();
        let mut now = Instant::now();
        let mut state = ProcessState::default();
        assert_eq!(intent.claim(&state, now, 7), None);
        intent.note_start(false);
        intent.note_start(true);
        for phase in [ProcessPhase::Running, ProcessPhase::Stopping] {
            state.phase = phase;
            assert_eq!(intent.claim(&state, now, 7), None);
            assert!(!intent.pending());
        }
        state.phase = ProcessPhase::Stopped;
        for seconds in [3, 6, 12, 24, 48, 60, 60] {
            assert_eq!(intent.claim(&state, now, 7), None);
            assert!(intent.pending());
            now += Duration::from_secs(seconds);
            assert_eq!(
                intent.claim(&state, now - Duration::from_millis(1), 7),
                None
            );
            assert_eq!(intent.claim(&state, now, 7), Some(Target::Applied));
            assert!(!intent.pending());
        }
        assert_eq!(intent.claim(&state, now, 7), None);
        assert!(intent.target.is_none());
    }

    #[test]
    fn launch_retry_honors_stop_watchdog_and_original_crash_budget() {
        let mut intent = CoreRecovery::default();
        let t = Instant::now();
        let failed = ProcessState {
            phase: ProcessPhase::Failed,
            ..Default::default()
        };
        intent.note_start(false);
        intent.claim(&failed, t, 5);
        assert_eq!(
            intent.claim(&failed, t + Duration::from_secs(3), 5),
            Some(Target::Launch)
        );
        intent.cancel(true);
        intent.note_start(true);
        assert!(intent.stop_pending());
        assert_eq!(intent.claim(&failed, t + Duration::from_secs(30), 5), None);
        intent.cancel(false);
        for (restarts, limit) in [(0, 0), (5, 5)] {
            intent.note_start(false);
            let state = ProcessState {
                restarts,
                ..failed.clone()
            };
            assert_eq!(intent.claim(&state, t, limit), None);
            assert!(intent.target.is_none());
        }
    }

    #[test]
    fn wake_and_busy_operations_never_consume_the_retry_budget() {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::with_paths(AppPaths::from_root(dir.path())).unwrap();
        service.inner.engine.with_recovery(|intent| {
            intent.note_start(true);
            intent.due = Some(Instant::now());
        });
        service.inner.engine.set_network_recovering_for_test(true);
        service.schedule_proxy_recovery();
        assert!(!service.is_busy(&OpKind::Core));
        let mesh_guard = service.hold_busy_for_test(OpKind::Mesh);
        service.inner.engine.set_network_recovering_for_test(false);
        service.schedule_proxy_recovery();
        drop(mesh_guard);
        assert_eq!(
            service.inner.engine.with_recovery(|intent| intent.attempts),
            0
        );
        let core_guard = service.hold_busy_for_test(OpKind::Core);
        service.stop_core();
        service
            .inner
            .engine
            .with_recovery(|intent| intent.note_start(true));
        drop(core_guard);
        assert!(
            service
                .inner
                .engine
                .with_recovery(|intent| intent.target.is_none())
        );
    }

    #[test]
    fn manual_stop_and_unified_power_off_cancel_scheduled_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::with_paths(AppPaths::from_root(dir.path())).unwrap();
        for unified in [false, true] {
            service.inner.engine.with_recovery(|intent| {
                intent.note_start(false);
                intent.note_start(true);
                intent.claim(&ProcessState::default(), Instant::now(), 5);
                assert!(intent.pending());
            });
            if unified {
                service.toggle_proxy_and_mesh();
            } else {
                service.stop_core();
            }
            assert!(
                service
                    .inner
                    .engine
                    .with_recovery(|intent| intent.target.is_none())
            );
            assert!(!service.is_busy(&OpKind::Core));
        }
    }
}
