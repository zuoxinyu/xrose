//! User-triggered host and resolver diagnostics.
use super::*;

impl AppService {
    /// Validate the applied mesh path before emitting diagnostic traffic.
    pub(crate) fn mesh_diagnostic_config(
        &self,
        model: &AppModel,
        settings: &Settings,
    ) -> Result<(AppModel, Settings)> {
        let target = model
            .mesh_mode
            .target
            .as_ref()
            .ok_or_else(|| Error::config("请先选择组网出口"))?;
        if !self.is_running()
            || !self.inner.engine.core().native_tun_active()
            || !self
                .inner
                .engine
                .core()
                .applied_model()
                .is_some_and(|applied| {
                    applied.work_mode == WorkMode::Mesh
                        && applied.mesh_mode.target.as_ref() == Some(target)
                })
            || !self
                .inner
                .mesh
                .controller()
                .snapshot()
                .networks
                .iter()
                .any(|network| {
                    network.profile_id == target.profile_id
                        && network.phase == crate::mesh::MeshPhase::Connected
                })
        {
            return Err(Error::config(
                "组网出口尚未连接或系统流量接管未就绪，请连接后重新诊断",
            ));
        }
        let runtime = self
            .inner
            .engine
            .core()
            .mesh_exit_runtime()
            .ok_or_else(|| Error::config("组网出口不可用，请重新连接"))?;
        crate::adapters::mesh_runtime_model(model, settings, &runtime)
    }

    /// Blocking entry point for the CLI and the service's diagnostics worker.
    pub fn collect_network_report(&self) -> system::net_diag::NetworkReport {
        let helper = privilege::status();
        self.inner.system.set_helper_status(helper.clone());
        // Keep potentially slow OS commands outside the proxy mutex read by snapshots.
        let manager = crate::system::ProxyManager::new(self.paths().proxy_snapshot());
        system::net_diag::collect(
            &self.model(),
            &self.settings(),
            &self.inner.mesh.controller().snapshot(),
            &manager,
            &helper,
        )
    }

    /// Apply the current privacy setting at copy time, even for older samples.
    pub fn network_report_text(&self) -> Option<String> {
        let settings = self.settings();
        let report = self.inner.diagnostics.network_report_arc()?;
        let mut text = report.text(settings.privacy_mode);
        if let Some(probe) = self.inner.diagnostics.nat_probe_clone() {
            text.push('\n');
            text.push_str(
                &probe
                    .visible(settings.privacy_mode)
                    .summary(settings.language),
            );
        }
        Some(text)
    }

    pub fn refresh_network_report(&self) {
        let Some(_op) = self
            .inner
            .shell
            .ops()
            .try_acquire_one(OpKind::NetworkReport)
        else {
            return;
        };
        self.refresh_doctor();
        let service = self.clone();
        self.spawn(async move {
            let _op = _op;
            let worker = service.clone();
            match tokio::task::spawn_blocking(move || worker.collect_network_report()).await {
                Ok(report) => service.inner.diagnostics.set_network_report(report),
                Err(_) => service.toast(ToastLevel::Error, "读取系统网络状态失败，请重新检查"),
            }
        });
    }

    pub fn compare_dns(&self, input: &str) -> Result<()> {
        let host = trace::parse_target(input).map_err(Error::config)?.host;
        if host.parse::<std::net::IpAddr>().is_ok() {
            return Err(Error::config(
                "DNS 对比需要域名，请在链路测试中输入域名或网址",
            ));
        }
        let Some(_op) = self.inner.shell.ops().try_acquire_one(OpKind::DnsProbe) else {
            return Ok(());
        };
        self.inner.diagnostics.clear_dns_comparison();
        let service = self.clone();
        self.spawn(async move {
            let _op = _op;
            let settings = service.settings();
            let core = service.core();
            let running = service.is_running();
            let mut model = running
                .then(|| core.applied_model())
                .flatten()
                .unwrap_or_else(|| (*service.model()).clone());
            let mode = match model.work_mode {
                WorkMode::Mesh => {
                    let mode = dns::probe::ProbeMode::Mesh(model.mesh_mode.dns);
                    match service.mesh_diagnostic_config(&model, &settings) {
                        Ok((effective, _)) => model = effective,
                        Err(error) => {
                            service.toast(ToastLevel::Error, error.to_string());
                            return;
                        }
                    }
                    mode
                }
                WorkMode::Direct => dns::probe::ProbeMode::Direct,
                WorkMode::Proxy => dns::probe::ProbeMode::Proxy,
            };
            let result = dns::probe::compare(
                host,
                model.dns,
                core.mesh_plan().dns,
                running,
                mode,
                core.active_proxy("socks"),
                core.active_proxy("http"),
                settings.language,
                settings.privacy_mode,
            )
            .await;
            service.inner.diagnostics.set_dns_comparison(result);
        });
        Ok(())
    }
}
