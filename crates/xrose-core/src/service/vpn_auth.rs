//! Live OpenVPN runtime status monitoring and interactive / SSO challenge actions.

use std::collections::HashSet;
use std::time::Duration;

use super::*;
use crate::runtime::vpn_api::{
    VpnApiClient, VpnChallengeKind, convert_status_update, validate_challenge_url,
};

#[derive(Default)]
pub(super) struct VpnMonitorState {
    target: Option<(Option<u32>, Option<String>, u32, u16, String)>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl VpnMonitorState {
    pub(super) fn stop(&mut self) {
        if let Some(handle) = self.task.take() {
            handle.abort();
        }
        self.target = None;
    }
}

impl AppService {
    /// Align the OpenVPN gRPC status stream with the currently running sing-box core.
    pub(super) fn sync_vpn_monitor(&self) {
        let state = self.inner.engine.core().state();
        let desired = if state.phase.is_alive() && !self.inner.shutting_down.load(Ordering::Acquire)
        {
            self.inner
                .engine
                .core()
                .vpn_api_endpoint()
                .map(|(port, secret)| {
                    (
                        state.pid,
                        state.helper_session.clone(),
                        state.restarts,
                        port,
                        secret,
                    )
                })
        } else {
            None
        };

        let changed = self.inner.telemetry.with_vpn_monitor(|monitor| {
            if monitor.target == desired {
                return false;
            }
            monitor.stop();
            monitor.target = desired.clone();
            true
        });
        if !changed {
            return;
        }
        self.inner.telemetry.clear_vpn_endpoints();
        self.publish_runtime_view();

        let Some((pid, helper_session, restarts, port, secret)) = desired.clone() else {
            return;
        };

        let weak = Arc::downgrade(&self.inner);
        let handle = self.inner.rt.spawn(async move {
            let mut seen_challenges: HashSet<String> = HashSet::new();
            let mut backoff_ms = 150u64;
            loop {
                let Some(inner) = weak.upgrade() else { break };
                if inner.shutting_down.load(Ordering::Acquire) {
                    break;
                }
                let state = inner.engine.core().state();
                if !state.phase.is_alive()
                    || state.pid != pid
                    || state.helper_session != helper_session
                    || state.restarts != restarts
                {
                    break;
                }
                let service = AppService {
                    inner: inner.clone(),
                };
                match VpnApiClient::connect(port, secret.clone()).await {
                    Ok(client) => match client.subscribe_openvpn_status().await {
                        Ok(mut stream) => {
                            backoff_ms = 150;
                            while let Ok(Some(update)) = stream.message().await {
                                if inner.shutting_down.load(Ordering::Acquire) {
                                    return;
                                }
                                let map = convert_status_update(update, now_unix());
                                for rt in map.values() {
                                    if let Some(challenge) = &rt.challenge
                                        && seen_challenges.insert(challenge.id.clone())
                                    {
                                        let node_name = service
                                            .model()
                                            .node(&rt.node_id)
                                            .map(|n| n.name.clone())
                                            .unwrap_or_else(|| rt.node_id.clone());
                                        let notice = match challenge.kind {
                                            VpnChallengeKind::OpenUrl => format!(
                                                "OpenVPN「{node_name}」需要浏览器 SSO 登录，请在节点列表点击登录"
                                            ),
                                            VpnChallengeKind::Credentials => format!(
                                                "OpenVPN「{node_name}」需要输入认证凭据，请在节点列表完成登录"
                                            ),
                                            VpnChallengeKind::Secret => format!(
                                                "OpenVPN「{node_name}」需要输入动态验证码，请在节点列表完成认证"
                                            ),
                                            VpnChallengeKind::Message => format!(
                                                "OpenVPN「{node_name}」收到认证提示，请在节点列表查看"
                                            ),
                                        };
                                        service.notify(ToastLevel::Warning, notice);
                                    }
                                }
                                inner.telemetry.set_vpn_endpoints(map);
                                service.publish_runtime_view();
                            }
                        }
                        Err(_) => {}
                    },
                    Err(_) => {}
                }
                tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                backoff_ms = (backoff_ms * 2).min(1500);
            }
            if let Some(inner) = weak.upgrade() {
                let state = inner.engine.core().state();
                if !state.phase.is_alive()
                    || state.pid != pid
                    || state.helper_session != helper_session
                    || state.restarts != restarts
                {
                    inner.telemetry.clear_vpn_endpoints();
                    AppService { inner }.publish_runtime_view();
                }
            }
        });
        self.inner.telemetry.with_vpn_monitor(|monitor| {
            if monitor.target == desired {
                monitor.task = Some(handle);
            } else {
                handle.abort();
            }
        });
    }

    pub fn open_vpn_challenge_url(&self, url: &str) {
        let valid = validate_challenge_url(url);
        if valid.is_empty() {
            self.toast(ToastLevel::Error, "OpenVPN 认证链接无效，已拒绝打开");
            return;
        }
        self.open_url(&valid);
    }

    pub fn submit_openvpn_challenge(
        &self,
        node_id: String,
        challenge_id: String,
        username: String,
        password: String,
        secret: String,
    ) {
        let Some((port, api_secret)) = self.inner.engine.core().vpn_api_endpoint() else {
            self.toast(ToastLevel::Error, "内核未运行或未启用 OpenVPN 认证接口");
            return;
        };
        let endpoint_tag = self
            .inner
            .telemetry
            .vpn_endpoint_tag(&node_id)
            .unwrap_or_else(|| format!("node-{node_id}"));
        let Some(_op) = self
            .inner
            .shell
            .ops()
            .try_acquire_one(OpKind::VpnAuth(node_id.clone()))
        else {
            return;
        };
        let service = self.clone();
        self.spawn(async move {
            let _op = _op;
            let result = match VpnApiClient::connect(port, api_secret).await {
                Ok(client) => {
                    client
                        .submit_openvpn_challenge(
                            endpoint_tag,
                            challenge_id,
                            username,
                            password,
                            secret,
                        )
                        .await
                }
                Err(err) => Err(err),
            };
            drop(_op);
            match result {
                Ok(()) => service.toast(ToastLevel::Info, "已提交 OpenVPN 认证信息"),
                Err(err) => service.toast(ToastLevel::Error, err.to_string()),
            }
        });
    }

    pub fn cancel_openvpn_challenge(&self, node_id: String, challenge_id: String) {
        let Some((port, api_secret)) = self.inner.engine.core().vpn_api_endpoint() else {
            self.toast(ToastLevel::Error, "内核未运行或未启用 OpenVPN 认证接口");
            return;
        };
        let endpoint_tag = self
            .inner
            .telemetry
            .vpn_endpoint_tag(&node_id)
            .unwrap_or_else(|| format!("node-{node_id}"));
        let Some(_op) = self
            .inner
            .shell
            .ops()
            .try_acquire_one(OpKind::VpnAuth(node_id.clone()))
        else {
            return;
        };
        let service = self.clone();
        self.spawn(async move {
            let _op = _op;
            let result = match VpnApiClient::connect(port, api_secret).await {
                Ok(client) => {
                    client
                        .cancel_openvpn_challenge(endpoint_tag, challenge_id)
                        .await
                }
                Err(err) => Err(err),
            };
            drop(_op);
            if let Err(err) = result {
                service.toast(ToastLevel::Error, err.to_string());
            }
        });
    }
}
