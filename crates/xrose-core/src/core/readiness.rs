//! Keep unverified starts out of the applied configuration and the watchdog.
use super::{
    CompiledConfig, CoreKind, CoreManager, Error, LogStream, ProcessPhase, ProcessState,
    ProcessSupervisor, Result, Settings, SpawnSpec, WatchdogConfig, adapters, startup_ready,
};
use crate::{
    runtime::{ClashClient, clash::ProxiesResponse},
    settings::LogLevel,
    system,
};
use std::{
    net::{Ipv4Addr, SocketAddr},
    time::Duration,
};
use tokio::time::{Instant, sleep, timeout};

const POLL: Duration = Duration::from_millis(200);
const NORMAL_START: Duration = Duration::from_secs(30);
const SLOW_TUN_START: Duration = Duration::from_secs(60);
const SELECT_TIMEOUT: Duration = Duration::from_secs(15);

fn watchdog(settings: &Settings) -> WatchdogConfig {
    WatchdogConfig {
        enabled: settings.watchdog,
        max_retries: settings.watchdog_max_retries,
    }
}

// Also restore on cancellation or a failed stop during rollback.
struct RestoreWatchdog<'a>(&'a ProcessSupervisor, WatchdogConfig);

impl Drop for RestoreWatchdog<'_> {
    fn drop(&mut self) {
        self.0.set_watchdog(self.1);
    }
}

impl CoreManager {
    pub(super) async fn stop_for_replacement(&self) -> Result<()> {
        let Err(error) = self.supervisor.stop().await else {
            return Ok(());
        };
        if !cfg!(windows) {
            return Err(error);
        }
        // The stop signal is already queued. A slow helper may not have returned
        // the child yet and can briefly report Running before processing it.
        self.logs.push(
            LogStream::App,
            LogLevel::Warn,
            "内核停止超时，正在等待提权助手完成清理",
        );
        self.timed_start_step("等待旧内核停止", SLOW_TUN_START, async {
            while self.state().phase.is_alive() {
                sleep(POLL).await;
            }
            Ok(())
        })
        .await
    }

    pub(super) async fn launch_checked(
        &self,
        spec: SpawnSpec,
        compiled: &CompiledConfig,
        settings: &Settings,
        replacing: bool,
    ) -> Result<()> {
        let selectors: Vec<_> = if compiled.core == CoreKind::SingBox {
            adapters::singbox::selector_defaults(compiled).collect()
        } else {
            Vec::new()
        };
        let requested = watchdog(settings);
        if !replacing && selectors.is_empty() {
            return self.supervisor.start(spec, requested).await;
        }
        let budget = if cfg!(windows) && spec.elevated_tun {
            SLOW_TUN_START
        } else {
            NORMAL_START
        };
        self.supervisor
            .start(
                spec,
                WatchdogConfig {
                    enabled: false,
                    max_retries: 0,
                },
            )
            .await?;
        let mut restore = RestoreWatchdog(&self.supervisor, requested);
        if replacing && let Some(old) = self.applied.lock().as_ref() {
            restore.1 = watchdog(&old.settings);
        }
        let verified = if selectors.is_empty() {
            self.wait_for_inbounds(compiled).await
        } else {
            self.restore_selectors(compiled, settings.api_port, &selectors, budget, replacing)
                .await
        };
        if let Err(error) = verified {
            // This includes a failed restoration, not just the first candidate.
            self.stop_for_replacement().await?;
            return Err(error);
        }
        restore.1 = requested;
        Ok(())
    }

    async fn wait_for_inbounds(&self, compiled: &CompiledConfig) -> Result<()> {
        let started = Instant::now();
        loop {
            let state = self.state();
            let ready = inbounds_ready(compiled, &state, started.elapsed());
            if startup_ready(state.phase, ready, started.elapsed() >= NORMAL_START)? {
                return Ok(());
            }
            sleep(Duration::from_millis(100)).await;
        }
    }

    async fn timed_start_step<T>(
        &self,
        name: &str,
        budget: Duration,
        work: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let start = Instant::now();
        let result = timeout(budget, work).await.unwrap_or_else(|_| {
            Err(Error::process(format!(
                "{name}超时，请检查内核和提权助手状态"
            )))
        });
        let (level, status) = match &result {
            Ok(_) => (LogLevel::Info, "完成"),
            Err(_) if start.elapsed() >= budget => (LogLevel::Warn, "超时"),
            Err(_) => (LogLevel::Warn, "失败"),
        };
        self.logs.push(
            LogStream::App,
            level,
            format!("{name}{status}，耗时 {} 毫秒", start.elapsed().as_millis()),
        );
        result
    }

    /// sing-box prefers its cache over configured defaults. The API can appear
    /// well after the process and mixed inbound, especially after S0 standby.
    async fn restore_selectors(
        &self,
        compiled: &CompiledConfig,
        port: u16,
        selectors: &[(&str, &str)],
        budget: Duration,
        replacing: bool,
    ) -> Result<()> {
        let started = Instant::now();
        let pid = self
            .timed_start_step("等待内核进程启动", budget, async {
                loop {
                    if let Some(pid) = startup_pid(&self.state(), None)? {
                        return Ok(pid);
                    }
                    sleep(POLL).await;
                }
            })
            .await?;
        let client = ClashClient::new(port, "");
        let initial = self
            .timed_start_step("等待内核控制接口就绪", budget, async {
                loop {
                    let state = self.state();
                    startup_pid(&state, Some(pid))?;
                    if (!replacing || inbounds_ready(compiled, &state, started.elapsed()))
                        && self.owns_api(pid, port).await?
                        && let Ok(response) = client.proxies().await
                        && selectors_ready(&response, selectors)
                    {
                        return Ok(response);
                    }
                    sleep(POLL).await;
                }
            })
            .await?;
        let mismatched = mismatched_selectors(&initial, selectors);
        if mismatched.is_empty() {
            startup_pid(&self.state(), Some(pid))?;
            return Ok(());
        }
        self.timed_start_step("恢复出站组节点选择", SELECT_TIMEOUT, async {
            for &(group, tag) in &mismatched {
                loop {
                    if self.owns_api(pid, port).await? && client.select(group, tag).await.is_ok() {
                        break;
                    }
                    sleep(POLL).await;
                }
            }
            startup_pid(&self.state(), Some(pid))?;
            Ok(())
        })
        .await
    }

    async fn owns_api(&self, pid: u32, port: u16) -> Result<bool> {
        let state = self.state();
        startup_pid(&state, Some(pid))?;
        let owned = tokio::task::spawn_blocking(move || {
            // Elevated Unix children may hide sockets from their GUI owner.
            #[cfg(not(windows))]
            if let Some(session) = state.helper_session.as_deref()
                && let Some(endpoints) = system::tun_process::session_listeners(session, pid)
            {
                return owns_loopback(&endpoints, port);
            }
            system::port_owner::listeners(pid)
                .is_ok_and(|endpoints| owns_loopback(&endpoints, port))
        })
        .await
        .unwrap_or(false);
        startup_pid(&self.state(), Some(pid))?;
        Ok(owned)
    }
}

fn owns_loopback(endpoints: &[SocketAddr], port: u16) -> bool {
    endpoints
        .iter()
        .any(|a| a.port() == port && a.ip().to_canonical() == Ipv4Addr::LOCALHOST)
}

fn selectors_ready(response: &ProxiesResponse, selectors: &[(&str, &str)]) -> bool {
    selectors.iter().all(|&(group, tag)| {
        response
            .proxies
            .get(group)
            .is_some_and(|g| g.all.iter().any(|t| t == tag))
    })
}

fn mismatched_selectors<'a>(
    response: &ProxiesResponse,
    selectors: &[(&'a str, &'a str)],
) -> Vec<(&'a str, &'a str)> {
    selectors
        .iter()
        .copied()
        .filter(|&(group, tag)| {
            response.proxies.get(group).and_then(|g| g.now.as_deref()) != Some(tag)
        })
        .collect()
}

fn startup_pid(state: &ProcessState, expected: Option<u32>) -> Result<Option<u32>> {
    match state.phase {
        ProcessPhase::Starting if expected.is_none() => Ok(None),
        ProcessPhase::Running if expected.is_none() || state.pid == expected => Ok(state.pid),
        _ => Err(Error::process("内核已停止或发生切换，请检查内核启动日志")),
    }
}

fn inbounds_ready(_compiled: &CompiledConfig, state: &ProcessState, elapsed: Duration) -> bool {
    let ready = state.phase == ProcessPhase::Running && elapsed >= Duration::from_secs(2);
    #[cfg(windows)]
    let ready = ready
        && state.pid.is_some_and(|pid| {
            _compiled
                .inbounds
                .iter()
                .filter(|i| i.port != 0 && ["mixed", "http", "socks"].contains(&i.kind.as_str()))
                .all(|i| system::port_owner::owns_listener(pid, i.port))
        });
    ready
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_must_be_running_and_remain_the_same_child() {
        let mut state = ProcessState {
            phase: ProcessPhase::Starting,
            ..Default::default()
        };
        assert_eq!(startup_pid(&state, None).unwrap(), None);
        state.phase = ProcessPhase::Running;
        assert_eq!(startup_pid(&state, None).unwrap(), None);
        state.pid = Some(7);
        assert_eq!(startup_pid(&state, None).unwrap(), Some(7));
        assert!(startup_pid(&state, Some(8)).is_err());
        for phase in [
            ProcessPhase::Starting,
            ProcessPhase::Stopping,
            ProcessPhase::Stopped,
            ProcessPhase::Failed,
        ] {
            state.phase = phase;
            assert!(matches!(
                startup_pid(&state, Some(7)),
                Err(Error::Process(_))
            ));
        }
    }

    #[test]
    fn requires_exact_api_listener_and_all_expected_selections() {
        let api = SocketAddr::from((Ipv4Addr::LOCALHOST, 9000));
        assert!(!owns_loopback(&[], 9000));
        assert!(!owns_loopback(&[api], 9001));
        assert!(!owns_loopback(
            &[SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 9000))],
            9000
        ));
        assert!(owns_loopback(&[api], 9000));
        let mut response = ProxiesResponse::default();
        let selections = [("group-a", "node-a"), ("group-b", "node-b")];
        for (group, tag) in selections {
            assert!(!selectors_ready(&response, &selections));
            response
                .proxies
                .entry(group.into())
                .or_default()
                .all
                .push(tag.into());
        }
        assert!(selectors_ready(&response, &selections));
        assert!(!selectors_ready(&response, &[("group-a", "node-b")]));
    }

    #[test]
    fn mismatched_selectors_filters_only_groups_overridden_by_cache() {
        let mut response = ProxiesResponse::default();
        response.proxies.insert(
            "group-proxy".into(),
            crate::runtime::clash::ClashProxy {
                now: Some("node-hk".into()),
                all: vec!["node-hk".into(), "node-chain".into()],
                ..Default::default()
            },
        );
        response.proxies.insert(
            "group-matched".into(),
            crate::runtime::clash::ClashProxy {
                now: Some("node-us".into()),
                all: vec!["node-hk".into(), "node-us".into()],
                ..Default::default()
            },
        );
        response.proxies.insert(
            "group-unknown".into(),
            crate::runtime::clash::ClashProxy {
                now: None,
                all: vec!["node-a".into(), "node-b".into()],
                ..Default::default()
            },
        );
        let selectors = [
            ("group-proxy", "node-chain"),
            ("group-matched", "node-us"),
            ("group-unknown", "node-b"),
        ];
        assert_eq!(
            mismatched_selectors(&response, &selectors),
            vec![("group-proxy", "node-chain"), ("group-unknown", "node-b")]
        );
    }

    #[tokio::test]
    async fn stage_timeout_is_retryable_and_does_not_poison_the_next_stage() {
        let temp = tempfile::tempdir().unwrap();
        let manager = CoreManager::new(
            super::super::AppPaths::from_root(temp.path()),
            super::super::LogBus::new(8),
        );
        let failed = manager
            .timed_start_step::<()>("等待进程", Duration::ZERO, std::future::pending())
            .await;
        assert!(matches!(failed, Err(Error::Process(message)) if message.contains("等待进程超时")));
        let ready = manager
            .timed_start_step("等待接口", NORMAL_START, async { Ok(()) })
            .await;
        assert!(ready.is_ok());
        let logs = manager.logs().recent(8, LogLevel::Trace, "");
        assert!(logs.iter().any(|l| l.message.contains("等待进程超时")));
        assert!(logs.iter().any(|l| l.message.contains("等待接口完成")));
    }
}
