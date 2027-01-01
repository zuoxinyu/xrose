//! Serialize desktop proxy changes on a blocking worker. Snapshots only read cached UI state.
use super::*;
use crate::system::ProxyManager;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Change {
    Enable,
    Refresh,
    Restore,
    Recover,
}

impl Change {
    fn enabling(self) -> bool {
        matches!(self, Self::Enable | Self::Refresh)
    }
}

#[derive(Default)]
pub(super) struct Requests {
    next: Option<Change>,
    target: Option<bool>,
    closing: bool,
    stopping_core: bool,
    managed: bool,
}

impl AppService {
    pub fn open_system_proxy_settings(&self) {
        let service = self.clone();
        self.spawn(async move {
            if !service.inner.system.proxy_backend().open_settings().await {
                service.toast(ToastLevel::Error, match service.settings().language {
                    crate::settings::Language::Zh => "无法打开系统代理页面，请从系统网络设置中查看",
                    crate::settings::Language::En => "Could not open proxy settings. Open the network settings for this device.",
                });
            }
        });
    }

    pub fn proxy_env_command(&self) -> crate::Result<system::proxy::shell::ProxyEnvCommand> {
        system::proxy::shell::for_default_shell(&self.settings())
    }

    pub fn set_system_proxy(&self, enabled: bool) {
        if enabled && self.model().work_mode == WorkMode::Mesh {
            self.toast(ToastLevel::Info, "组网模式已接管系统流量，无需开启系统代理");
            return;
        }
        self.inner.system.with_proxy_requests(|requests| {
            self.queue_proxy(
                requests,
                if enabled {
                    Change::Enable
                } else {
                    Change::Restore
                },
            );
        });
    }

    pub(super) fn recover_system_proxy(&self) {
        self.inner
            .system
            .with_proxy_requests(|requests| self.queue_proxy(requests, Change::Recover));
    }

    #[cfg(windows)]
    pub(super) fn resume_startup_proxy(&self) {
        if !self.is_running()
            || self.inner.last_start_failed.load(Ordering::Relaxed)
            || self.model().work_mode == WorkMode::Mesh
            || self.inner.mesh_proxy_suspended.load(Ordering::Acquire)
            || self.inner.paths.proxy_snapshot().exists()
        {
            return;
        }
        let settings = self.settings();
        self.inner.system.with_proxy_requests(|requests| {
            if requests.target.is_none()
                && settings.startup_proxy
                && settings.resume_system_proxy
                && !settings.system_proxy
            {
                self.queue_proxy(requests, Change::Enable);
            }
        });
    }

    fn queue_proxy(&self, requests: &mut Requests, change: Change) {
        let enabled = change.enabling();
        if requests.closing || (enabled && requests.stopping_core) {
            return;
        }
        if !(change == Change::Refresh && requests.next == Some(Change::Enable)) {
            requests.next = Some(change);
        }
        let running = requests.target.replace(enabled).is_some();
        requests.managed = true;
        if running {
            return;
        }
        let op = self.inner.shell.ops().try_acquire_one(OpKind::Proxy);
        let service = self.clone();
        self.inner
            .rt
            .spawn_blocking(move || service.run_proxy_changes(op));
    }

    pub fn reapply_system_proxy(&self) {
        if self.model().work_mode == WorkMode::Mesh
            || self.inner.mesh_proxy_suspended.load(Ordering::Acquire)
        {
            return;
        }
        let settings_enabled = self.settings().system_proxy;
        let status = self.system_proxy_status();
        self.inner.system.with_proxy_requests(|requests| {
            let enabled = requests.target.unwrap_or(settings_enabled);
            if enabled
                && (requests.target.is_some()
                    || !matches!(
                        status,
                        Some(
                            system::proxy::SystemProxyStatus::Off
                                | system::proxy::SystemProxyStatus::External
                        )
                    ))
            {
                self.queue_proxy(requests, Change::Refresh);
            }
        });
    }

    pub(super) async fn suspend_proxy_for_mesh(&self) -> Result<()> {
        self.inner
            .mesh_proxy_suspended
            .store(true, Ordering::Release);
        if self.settings().system_proxy || self.inner.paths.proxy_snapshot().exists() {
            self.set_system_proxy(false);
            self.inner.shell.ops().wait_idle(&[OpKind::Proxy]).await;
            if self.inner.paths.proxy_snapshot().exists() {
                return Err(Error::other(
                    "系统代理未能还原，请先关闭系统代理后重试组网模式",
                ));
            }
        }
        Ok(())
    }

    pub(super) async fn update_mode_system_proxy(&self, op: &OpGuard) -> Result<()> {
        if self.model().work_mode == WorkMode::Mesh {
            return self.suspend_proxy_for_mesh().await;
        }
        self.restore_mesh_split_target(op).await?;
        let suspended = self
            .inner
            .mesh_proxy_suspended
            .swap(false, Ordering::AcqRel);
        if suspended && self.settings().system_proxy {
            self.set_system_proxy(true);
        } else {
            self.reapply_system_proxy();
        }
        Ok(())
    }

    pub(super) fn stop_managed_proxy(&self) {
        let system_proxy = self.settings().system_proxy;
        self.inner.system.with_proxy_requests(|requests| {
            requests.stopping_core = true;
            if requests.target.is_some() || system_proxy {
                self.queue_proxy(requests, Change::Restore);
            }
        });
    }

    pub(super) fn finish_core_stop(&self) {
        self.inner
            .system
            .with_proxy_requests(|requests| requests.stopping_core = false);
    }

    fn run_proxy_changes(&self, op: Option<OpGuard>) {
        let _op = op;
        let manager = self.inner.system.lock_proxy();
        loop {
            let next =
                self.inner
                    .system
                    .with_proxy_requests(|requests| match requests.next.take() {
                        Some(enabled) if !requests.closing => Some(enabled),
                        _ => {
                            requests.target = None;
                            None
                        }
                    });
            let Some(next) = next else {
                drop(_op);
                return;
            };
            let enabled = next.enabling();
            #[cfg(windows)]
            if enabled && !self.wait_for_proxy_listener() {
                continue;
            }
            let result = if enabled {
                self.apply_desktop_proxy(&manager, next == Change::Refresh)
            } else {
                manager.restore()
            };
            match result {
                Ok(()) => {
                    if !enabled {
                        self.inner.system.stop_pac();
                    }
                    #[cfg(target_os = "macos")]
                    if !enabled {
                        self.inner.system.clear_proxy_expected();
                    }
                    self.record_proxy_state(enabled, Some(next));
                }
                Err(error) => {
                    if enabled && manager.has_snapshot() {
                        if let Err(restore) = manager.restore() {
                            self.record_proxy_state(true, None);
                            self.notify(ToastLevel::Error, format!("设置系统代理失败：{error}。还原失败：{restore}，请重试关闭系统代理"));
                            continue;
                        }
                    }
                    if enabled {
                        self.inner.system.stop_pac();
                    }
                    #[cfg(target_os = "macos")]
                    if !manager.has_snapshot() {
                        self.inner.system.clear_proxy_expected();
                    }
                    self.record_proxy_state(manager.has_snapshot(), None);
                    self.notify(
                        ToastLevel::Error,
                        format!(
                            "{}失败：{error}",
                            if enabled {
                                "启用系统代理"
                            } else {
                                "还原系统代理"
                            }
                        ),
                    );
                }
            }
        }
    }

    // The supervisor returns after scheduling its child. Wait off the UI thread
    // until the correct child owns the listener. New requests supersede this one.
    #[cfg(windows)]
    fn wait_for_proxy_listener(&self) -> bool {
        use std::time::{Duration, Instant};
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let cancelled = self.inner.system.with_proxy_requests(|requests| {
                requests.closing
                    || requests.stopping_core
                    || requests.next.is_some()
                    || self.inner.shutting_down.load(Ordering::Acquire)
            });
            if cancelled {
                return false;
            }
            let state = self.inner.core.state();
            if state.phase == ProcessPhase::Running
                && let Some(http) = self.inner.core.active_proxy("http")
                && state
                    .pid
                    .is_some_and(|pid| crate::system::port_owner::owns_listener(pid, http.port))
            {
                let latest = self.inner.core.state();
                if latest.phase == ProcessPhase::Running && latest.pid == state.pid {
                    return self.inner.system.with_proxy_requests(|requests| {
                        requests.next.is_none()
                            && !requests.stopping_core
                            && !requests.closing
                            && !self.inner.shutting_down.load(Ordering::Acquire)
                    });
                }
            }
            if !matches!(state.phase, ProcessPhase::Starting | ProcessPhase::Running)
                || Instant::now() >= deadline
            {
                self.notify(
                    ToastLevel::Error,
                    "系统代理未启用：请检查内核进程和 HTTP 或混合端口是否已就绪",
                );
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn record_proxy_state(&self, enabled: bool, _change: Option<Change>) {
        if self.inner.mesh_proxy_suspended.load(Ordering::Acquire) {
            return;
        }
        let update_resume = matches!(
            _change,
            Some(Change::Enable | Change::Refresh | Change::Restore)
        );
        if let Err(err) = self.inner.config.record_proxy_state(enabled, update_resume) {
            self.toast(ToastLevel::Error, format!("保存系统代理状态失败：{err}"));
        }
    }

    fn apply_desktop_proxy(&self, manager: &ProxyManager, refresh: bool) -> crate::Result<()> {
        let http = self
            .inner
            .core
            .active_proxy("http")
            .ok_or_else(|| Error::other("请先启动带 HTTP 或混合入站的内核，再开启系统代理"))?;
        let socks = self.inner.core.active_proxy("socks");
        let settings = self.settings();
        let model = self
            .inner
            .core
            .applied_model()
            .unwrap_or_else(|| (*self.model()).clone());
        let pac_url = if system::pac::use_pac(
            settings.pac_enabled,
            model.work_mode,
            self.inner.core.native_tun_active(),
        ) {
            let mut direct_domains = Vec::new();
            let mut direct_cidrs = vec![
                "10.0.0.0/8".to_string(),
                "172.16.0.0/12".to_string(),
                "192.168.0.0/16".to_string(),
            ];
            for rule in model.routing.effective_rules() {
                if rule.action.kind == crate::model::RouteActionKind::Direct {
                    direct_domains.extend(rule.matchers.domains.iter().cloned());
                    direct_domains.extend(rule.matchers.domain_suffixes.iter().cloned());
                    direct_cidrs.extend(rule.matchers.ip_cidrs.iter().cloned());
                }
            }
            let pac = system::build_pac(&http.host, http.port, &direct_domains, &direct_cidrs);

            let plan = self.inner.core.mesh_plan();
            let url = self
                .inner
                .system
                .upsert_pac(pac, settings.pac_port, &plan)?;
            Some(url)
        } else {
            None
        };
        let socks = socks.as_ref().map(|p| (p.host.as_str(), p.port));
        manager.apply_endpoints(&http.host, http.port, socks, pac_url.as_deref(), refresh)?;
        #[cfg(target_os = "macos")]
        {
            self.inner
                .system
                .expect_proxy(&http.host, http.port, socks, pac_url.as_deref());
        }
        if pac_url.is_none() {
            self.inner.system.stop_pac();
        }
        Ok(())
    }

    pub(super) fn system_proxy_status(&self) -> Option<system::proxy::SystemProxyStatus> {
        #[cfg(target_os = "macos")]
        {
            self.inner.system.system_proxy_status()
        }
        #[cfg(not(target_os = "macos"))]
        {
            None
        }
    }

    #[cfg(target_os = "macos")]
    pub fn observe_system_proxy(&self) -> Option<impl Drop> {
        let observation = self.inner.system.clone_proxy_observation();
        system::proxy::observer::subscribe(observation)
    }

    #[cfg(target_os = "macos")]
    pub fn observe_uplink_interface(&self) -> Option<impl Drop> {
        let weak = Arc::downgrade(&self.inner);
        system::network::subscribe_auto_fallback_changes(move |_next| {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let service = AppService { inner };
            if service.settings().outbound_interface_mode
                == crate::settings::OutboundInterfaceMode::Auto
            {
                service.mark_dirty();
            }
        })
    }

    pub(super) fn close_system_proxy(&self) {
        let managed = self.inner.system.with_proxy_requests(|requests| {
            requests.closing = true;
            requests.next = None;
            requests.managed
        });
        if managed {
            let manager = self.inner.system.lock_proxy();
            if let Err(err) = manager.restore() {
                self.notify(ToastLevel::Error, format!("退出时还原系统代理失败：{err}"));
            } else {
                self.record_proxy_state(false, None);
            }
        }
        self.inner.system.stop_pac();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn exit_and_crash_cleanup_preserve_choice_but_manual_disable_clears_it() {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::with_paths(AppPaths::from_root(dir.path())).unwrap();
        service.with_settings_for_test(|s| s.startup_proxy = true);
        service.record_proxy_state(true, Some(Change::Enable));
        service
            .inner
            .system
            .with_proxy_requests(|requests| requests.managed = true);
        assert!(!service.inner.paths.proxy_snapshot().exists());
        service.close_system_proxy();
        let after_exit = Settings::load(&service.paths().settings_file()).unwrap();
        assert!(after_exit.resume_system_proxy);
        assert!(!after_exit.system_proxy);
        service.record_proxy_state(false, Some(Change::Recover));
        assert!(service.settings().resume_system_proxy);
        service.record_proxy_state(false, Some(Change::Restore));
        let after_disable = Settings::load(&service.paths().settings_file()).unwrap();
        assert!(!after_disable.resume_system_proxy);
        assert!(after_disable.startup_proxy);
    }

    #[cfg(windows)]
    #[test]
    fn settings_save_does_not_clobber_a_newer_proxy_choice() {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::with_paths(AppPaths::from_root(dir.path())).unwrap();
        let mut stale = (*service.settings()).clone();
        stale.start_minimized = !stale.start_minimized;
        service.record_proxy_state(true, Some(Change::Enable));
        service.save_settings(&stale).unwrap();
        let after_save = Settings::load(&service.paths().settings_file()).unwrap();
        assert!(after_save.system_proxy && after_save.resume_system_proxy);
        assert_eq!(after_save.start_minimized, stale.start_minimized);
    }

    #[cfg(windows)]
    #[test]
    fn stopped_core_and_cancelled_request_do_not_touch_os_proxy() {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::with_paths(AppPaths::from_root(dir.path())).unwrap();
        service.with_settings_for_test(|s| {
            s.startup_proxy = true;
            s.resume_system_proxy = true;
        });
        service.resume_startup_proxy();
        assert!(!service.is_busy(&OpKind::Proxy));
        service
            .inner
            .system
            .with_proxy_requests(|requests| requests.next = Some(Change::Restore));
        assert!(!service.wait_for_proxy_listener());
        assert!(!service.inner.paths.proxy_snapshot().exists());
    }

    #[test]
    fn pending_os_change_keeps_snapshot_responsive_and_honors_last_request() {
        use std::time::Duration;
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::with_paths(AppPaths::from_root(dir.path())).unwrap();
        let backend = service.inner.system.lock_proxy();
        service.set_system_proxy(true);
        service.set_system_proxy(false);
        service.reapply_system_proxy();
        let view = service.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let task = std::thread::spawn(move || {
            let snapshot = view.snapshot();
            tx.send((
                snapshot.busy.contains(&OpKind::Proxy),
                snapshot.system_proxy_active,
            ))
            .unwrap();
        });
        let result = rx.recv_timeout(Duration::from_secs(3));
        let next = service
            .inner
            .system
            .with_proxy_requests(|requests| requests.next);
        drop(backend);
        task.join().unwrap();
        assert_eq!(result.unwrap(), (true, false));
        assert!(next == Some(Change::Restore));
        service.close_system_proxy();
        assert!(!service.inner.paths.proxy_snapshot().exists());
    }
}
