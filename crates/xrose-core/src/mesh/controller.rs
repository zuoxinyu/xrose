//! Unprivileged mesh controller. Only cached, redacted values reach the UI.
use super::{
    MeshPhase, MeshProfile, MeshProvider, MeshRuntimeView, MeshSecret, MeshSnapshot,
    PROTOCOL_VERSION,
    ipc::{self, MeshCommand, MeshRequest},
};
use crate::{Error, Result, paths::AppPaths, storage::Store};
use parking_lot::{Mutex, RwLock};
use std::{collections::BTreeMap, sync::Arc};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum StartState {
    #[default]
    Idle,
    Started,
    Closed,
}

/// Only an online worker owns a live generation. Dropping it closes every in-flight listener task.
#[derive(Clone)]
pub(crate) struct DiscoverySession {
    pub profile: String,
    pub generation: u64,
    pub stopped: CancellationToken,
}

struct ActiveSession {
    session: DiscoverySession,
    revision: u64,
    self_id: Option<MeshSecret>,
    ready: bool,
}

impl Drop for ActiveSession {
    fn drop(&mut self) {
        self.session.stopped.cancel();
    }
}

struct WorkerBinding {
    profile: String,
    worker_generation: u64,
    username: MeshSecret,
    password: MeshSecret,
    active: Option<ActiveSession>,
}

fn new_generation() -> u64 {
    // A fresh boot must not reuse a previous process's counter.
    (uuid::Uuid::new_v4().as_u128() as u64).max(1)
}

impl WorkerBinding {
    fn reconcile(&mut self, net: &MeshRuntimeView, status: &ipc::DiscoveryStatus) -> bool {
        if status.session_generation != self.worker_generation
            || self.profile != net.profile_id
            || net.user_stopped
            || status.endpoint.retired
            || matches!(
                net.phase,
                MeshPhase::Failed | MeshPhase::Disconnected | MeshPhase::Stopping
            )
        {
            return false;
        }
        if net.phase != MeshPhase::Connected || net.error.is_some() {
            self.active = None;
            return true;
        }
        let self_id = status.endpoint.self_id.clone();
        let ready = net.provider == MeshProvider::EasyTier
            || (self_id.as_ref().is_some_and(|id| !id.0.is_empty())
                && net.dns_suffix.as_ref().is_some_and(|s| !s.is_empty()));
        if self.active.as_ref().is_none_or(|old| {
            old.revision != status.endpoint.revision || old.self_id != self_id || old.ready != ready
        }) {
            self.active = Some(ActiveSession {
                session: DiscoverySession {
                    profile: self.profile.clone(),
                    generation: new_generation(),
                    stopped: CancellationToken::new(),
                },
                revision: status.endpoint.revision,
                self_id,
                ready,
            });
        }
        true
    }
}

#[derive(Default)]
struct DiscoveryBindings(BTreeMap<MeshProvider, WorkerBinding>);

impl DiscoveryBindings {
    fn prepare(&mut self, command: &MeshCommand) {
        match command {
            MeshCommand::Start {
                profile,
                session_generation,
                sync_username,
                sync_password,
                ..
            } => {
                self.0.insert(
                    profile.provider,
                    WorkerBinding {
                        profile: profile.id.clone(),
                        worker_generation: *session_generation,
                        username: sync_username.clone(),
                        password: sync_password.clone(),
                        active: None,
                    },
                );
            }
            MeshCommand::Stop { provider } | MeshCommand::Logout { provider } => {
                self.0.remove(provider);
            }
            MeshCommand::StopAll => self.0.clear(),
            _ => {}
        }
    }

    fn reconcile(
        &mut self,
        networks: &[MeshRuntimeView],
        statuses: &BTreeMap<String, ipc::DiscoveryStatus>,
    ) {
        self.0.retain(|provider, binding| {
            let mut matches = networks.iter().filter(|n| n.profile_id == binding.profile);
            let Some(net) = matches.next() else {
                return false;
            };
            if matches.next().is_some() || *provider != net.provider {
                return false;
            }
            let Some(status) = statuses.get(&net.profile_id) else {
                return false;
            };
            binding.reconcile(net, status)
        });
    }

    fn authenticated(&self, username: &[u8], password: &[u8]) -> Option<DiscoverySession> {
        let binding = self.0.get(&MeshProvider::Tailscale)?;
        if username.is_empty()
            || password.is_empty()
            || username != binding.username.0.as_bytes()
            || password != binding.password.0.as_bytes()
        {
            return None;
        }
        Some(binding.active.as_ref()?.session.clone())
    }

    fn current(&self, profile: &str) -> Option<(&WorkerBinding, &ActiveSession)> {
        let binding = self.0.values().find(|b| b.profile == profile)?;
        let active = binding.active.as_ref().filter(|a| a.ready)?;
        Some((binding, active))
    }
}

pub struct MeshController {
    start_state: Arc<Mutex<StartState>>,
    paths: AppPaths,
    store: Arc<Store>,
    session: MeshSecret,
    profiles: arc_swap::ArcSwap<Vec<MeshProfile>>,
    profiles_writer: Mutex<()>,
    discovery: RwLock<DiscoveryBindings>,
    ipc_lock: tokio::sync::Mutex<()>,
    pub(crate) sync_port: std::sync::atomic::AtomicU16,
    networks: RwLock<Vec<MeshRuntimeView>>,
    helper_executable: RwLock<Option<String>>,
    exit_bridges: RwLock<std::collections::BTreeMap<String, super::ExitBridge>>,
    installed: RwLock<bool>,
    #[cfg(test)]
    trust_test_session: std::sync::atomic::AtomicBool,
    pub operation: tokio::sync::Mutex<()>,
}
impl MeshController {
    pub fn new(paths: AppPaths, store: Arc<Store>) -> Result<Self> {
        let profiles = store.mesh_profiles()?;
        let installed = super::tailscale::archive_path(&paths).exists();
        Ok(Self {
            start_state: Default::default(),
            discovery: Default::default(),
            ipc_lock: Default::default(),
            sync_port: Default::default(),
            paths,
            store,
            session: MeshSecret(format!(
                "{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            )),
            profiles: arc_swap::ArcSwap::from_pointee(profiles),
            profiles_writer: Mutex::new(()),
            networks: RwLock::new(Vec::new()),
            helper_executable: Default::default(),
            exit_bridges: Default::default(),
            installed: RwLock::new(installed),
            #[cfg(test)]
            trust_test_session: std::sync::atomic::AtomicBool::new(false),
            operation: tokio::sync::Mutex::new(()),
        })
    }
    pub(crate) fn phase(&self, provider: MeshProvider) -> super::MeshPhase {
        MeshRuntimeView::for_provider(&self.networks.read(), provider)
            .map(|net| net.phase)
            .unwrap_or_default()
    }

    /// Read only from the authenticated helper response, not GUI executable metadata.
    pub(crate) fn helper_executable(&self) -> Option<String> {
        self.helper_executable.read().clone()
    }

    pub(crate) fn set_exit_bridge(&self, id: &str, bridge: Option<super::ExitBridge>) {
        let mut bridges = self.exit_bridges.write();
        if let Some(bridge) = bridge {
            bridges.insert(id.into(), bridge);
        } else {
            bridges.remove(id);
        }
    }

    pub(crate) fn profiles(&self) -> Arc<Vec<MeshProfile>> {
        self.profiles.load_full()
    }

    pub(crate) fn with_profiles_write<T>(
        &self,
        f: impl FnOnce(&mut Vec<MeshProfile>) -> Result<T>,
    ) -> Result<T> {
        let _guard = self.profiles_writer.lock();
        let mut next = (**self.profiles.load()).clone();
        let value = f(&mut next)?;
        self.profiles.store(Arc::new(next));
        Ok(value)
    }

    pub fn snapshot(&self) -> MeshSnapshot {
        MeshSnapshot {
            profiles: self
                .profiles
                .load()
                .iter()
                .map(MeshProfile::summary)
                .collect(),
            networks: self.networks.read().clone(),
            tailscale_installed: *self.installed.read(),
            supported: cfg!(any(windows, target_os = "macos", target_os = "linux")),
        }
    }

    pub(crate) fn add_log_redactions(&self, rules: &mut crate::core::logs::redact::RedactionRules) {
        rules.secret(&self.session.0);
        for binding in self.discovery.read().0.values() {
            rules.secret(&binding.username.0);
            rules.secret(&binding.password.0);
            if let Some(id) = binding.active.as_ref().and_then(|s| s.self_id.as_ref()) {
                rules.secret(&id.0);
            }
        }
        for bridge in self.exit_bridges.read().values() {
            rules.secret(&bridge.password.0);
        }
        let default_taildrop = super::tailscale_options::default_taildrop_directory(&self.paths);
        if let Some(raw) = default_taildrop.to_str()
            && !raw.is_empty()
        {
            rules.path(std::path::Path::new(raw), "$XROSE_TAILDROP_DEFAULT");
        }
        for profile in self.profiles.load().iter() {
            rules.mesh_profile(profile);
        }
        for network in self.networks.read().iter() {
            if let Some(dir) = &network.taildrop_dir
                && !dir.trim().is_empty()
            {
                rules.path(std::path::Path::new(dir), "$XROSE_TAILDROP");
            }
            if let Some(suffix) = &network.dns_suffix {
                rules.host(suffix, true);
            }
            for peer in &network.peers {
                if !peer.name.is_empty() {
                    rules.host(&peer.name, true);
                }
                for address in &peer.addresses {
                    rules.peer_address(address);
                }
                if let Some(ep) = &peer.endpoint
                    && let Ok(addr) = ep.parse::<std::net::SocketAddr>()
                {
                    rules.peer_address(&addr.ip().to_string());
                }
            }
        }
    }
    pub fn save(&self, mut profile: MeshProfile) -> Result<String> {
        if self.networks.read().iter().any(|n| {
            n.profile_id == profile.id
                && !matches!(
                    n.phase,
                    super::MeshPhase::Disconnected | super::MeshPhase::Failed
                )
        }) {
            return Err(Error::other("请先断开组网，再编辑连接配置"));
        }
        let _guard = self.profiles_writer.lock();
        let mut profiles = (**self.profiles.load()).clone();
        if let Some(old) = profiles.iter().find(|p| p.id == profile.id) {
            if profile.network_secret.0.is_empty() {
                profile.network_secret = old.network_secret.clone();
            }
            if !profile.tailscale.clear_auth_key && profile.tailscale.auth_key.0.is_empty() {
                profile.tailscale.auth_key = old.tailscale.auth_key.clone();
            }
            if !profile.tailscale.clear_control_proxy
                && profile.tailscale.control_proxy.0.is_empty()
            {
                profile.tailscale.control_proxy = old.tailscale.control_proxy.clone();
            }
            if !profile.easytier.config_server.clear_username
                && profile.easytier.config_server.username.0.is_empty()
            {
                profile.easytier.config_server.username =
                    old.easytier.config_server.username.clone();
            }
            if !profile.easytier.secure_mode.clear_private_key
                && profile.easytier.secure_mode.private_key.0.is_empty()
            {
                profile.easytier.secure_mode.private_key =
                    old.easytier.secure_mode.private_key.clone();
            }
            for group in &mut profile.easytier.acl.groups {
                if group.secret.0.is_empty()
                    && let Some(old_group) = old
                        .easytier
                        .acl
                        .groups
                        .iter()
                        .find(|g| g.name == group.name)
                {
                    group.secret = old_group.secret.clone();
                }
            }
        }
        profile.tailscale.clear_auth_key = false;
        profile.tailscale.clear_control_proxy = false;
        profile.easytier.config_server.clear_username = false;
        profile.easytier.secure_mode.clear_private_key = false;
        if profile.provider == MeshProvider::EasyTier
            && profile.easytier.config_server.enabled
            && profile.easytier.config_server.machine_id.trim().is_empty()
        {
            profile.easytier.config_server.machine_id = uuid::Uuid::new_v4().to_string();
        }
        if profile.provider == MeshProvider::EasyTier
            && !profile.easytier.config_server.enabled
            && profile.easytier.secure_mode.enabled
            && profile.easytier.secure_mode.private_key.0.trim().is_empty()
        {
            profile.easytier.secure_mode.private_key =
                MeshSecret(super::easytier_options::generate_x25519_private_key()?);
        }
        if profile.outbound_secret.0.is_empty() {
            profile.outbound_secret = profiles
                .iter()
                .find(|p| p.id == profile.id)
                .map(|p| p.outbound_secret.clone())
                .filter(|s| !s.0.is_empty())
                .unwrap_or_else(|| MeshSecret(uuid::Uuid::new_v4().simple().to_string()));
        }
        if profile.outbound_port != 0
            && profiles
                .iter()
                .any(|p| p.id != profile.id && p.outbound_port == profile.outbound_port)
        {
            return Err(Error::config("该出口出站端口已被其他组网配置使用"));
        }
        self.store.save_mesh_profile(&profile)?;
        let id = profile.id.clone();
        profiles.retain(|p| p.id != id);
        profiles.push(profile);
        self.profiles.store(Arc::new(profiles));
        Ok(id)
    }

    /// Persist exit-binding updates (`exit_node`, `outbound_port`, `outbound_secret`)
    /// without requiring the profile to disconnect first. Callers reconnect an
    /// active worker immediately afterwards.
    pub(crate) fn save_exit_binding(&self, mut profile: MeshProfile) -> Result<()> {
        profile.validate()?;
        let _guard = self.profiles_writer.lock();
        let mut profiles = (**self.profiles.load()).clone();
        let index = profiles
            .iter()
            .position(|p| p.id == profile.id)
            .ok_or_else(|| Error::config("组网配置不存在"))?;
        let mut expected = profiles[index].clone();
        expected.exit_node = profile.exit_node.clone();
        expected.outbound_port = profile.outbound_port;
        if profile.outbound_secret.0.is_empty() {
            profile.outbound_secret = profiles[index].outbound_secret.clone();
        }
        expected.outbound_secret = profile.outbound_secret.clone();
        if expected != profile {
            return Err(Error::other("请先断开组网，再编辑连接配置"));
        }
        if profile.outbound_port != 0
            && profiles
                .iter()
                .any(|p| p.id != profile.id && p.outbound_port == profile.outbound_port)
        {
            return Err(Error::config("该出口出站端口已被其他组网配置使用"));
        }
        self.store.save_mesh_profile(&profile)?;
        profiles[index] = profile;
        self.profiles.store(Arc::new(profiles));
        Ok(())
    }

    /// Derive the WireGuard portal client configuration on demand without storing
    /// the generated private key inside snapshots or logs.
    pub fn vpn_portal_client_config(&self, id: &str) -> Result<String> {
        let profile = self.profile(id)?;
        if profile.provider != MeshProvider::EasyTier
            || profile.easytier.config_server.enabled
            || !profile.easytier.vpn_portal.enabled
        {
            return Err(Error::config("该组网未启用 EasyTier WireGuard VPN 门户"));
        }
        profile.easytier.vpn_portal.validate()?;
        let client_net: ipnet::Ipv4Net = profile
            .easytier
            .vpn_portal
            .client_cidr
            .trim()
            .parse()
            .map_err(|_| Error::config("WireGuard VPN 门户客户端网段无效"))?;
        let listen: std::net::SocketAddr = profile
            .easytier
            .vpn_portal
            .wireguard_listen
            .trim()
            .parse()
            .map_err(|_| Error::config("WireGuard VPN 门户监听地址无效"))?;
        let keys = super::easytier::derive_vpn_portal_keys(
            &profile.network_name,
            &profile.network_secret.0,
        );
        let mut allowed_ips = std::collections::BTreeSet::new();
        allowed_ips.insert(client_net.trunc().to_string());
        if let Some(active) = self.networks.read().iter().find(|n| n.profile_id == id) {
            for route in &active.routes {
                if let Ok(net) = route.parse::<ipnet::Ipv4Net>() {
                    allowed_ips.insert(net.trunc().to_string());
                }
            }
            // In automatic mode only trust routes that passed worker checks.
            if !profile.easytier.auto_remote_subnets {
                for peer in &active.peers {
                    for subnet in &peer.subnets {
                        if let Ok(net) = subnet.parse::<ipnet::Ipv4Net>() {
                            allowed_ips.insert(net.trunc().to_string());
                        }
                    }
                }
            }
        }
        if let Ok(net) = profile.ipv4.trim().parse::<ipnet::Ipv4Net>() {
            allowed_ips.insert(net.trunc().to_string());
        }
        for subnet in profile
            .advertised_subnets
            .iter()
            .chain(profile.configured_remote_subnets())
        {
            if let Ok(net) = subnet.parse::<ipnet::Ipv4Net>() {
                allowed_ips.insert(net.trunc().to_string());
            }
        }
        let client_ip = std::net::Ipv4Addr::from(u32::from(client_net.network()) + 1);
        let allowed = allowed_ips.into_iter().collect::<Vec<_>>().join(", ");
        let endpoint_note = if listen.ip().is_unspecified() {
            " # 请替换为服务端可达 IP 或域名"
        } else {
            ""
        };
        Ok(format!(
            "[Interface]\nPrivateKey = {}\nAddress = {client_ip}/32\n\n[Peer]\nPublicKey = {}\nAllowedIPs = {allowed}\nEndpoint = {listen}{endpoint_note}\nPersistentKeepalive = 25\n",
            keys.client_private_b64, keys.server_public_b64,
        ))
    }

    pub fn outbound_node(&self, id: &str) -> Option<crate::model::Node> {
        let profiles = self.profiles.load();
        let profile = profiles
            .iter()
            .find(|p| p.id == id && p.outbound_port != 0)?;
        Some(outbound_node(profile))
    }

    /// Stable IDs keep group membership while profile ports/credentials change.
    pub fn sync_outbounds(&self, model: &mut crate::model::AppModel) {
        let ids: Vec<_> = self
            .profiles
            .load()
            .iter()
            .filter(|p| p.outbound_port != 0)
            .map(|p| p.id.clone())
            .collect();
        let stale: Vec<_> = model
            .nodes
            .iter()
            .filter(|n| {
                n.id.starts_with("mesh-exit-")
                    && n.tags.iter().any(|t| t == "mesh-exit")
                    && !ids.iter().any(|id| n.id == format!("mesh-exit-{id}"))
            })
            .map(|n| n.id.clone())
            .collect();
        for id in stale {
            model.remove_node(&id);
        }
        for id in ids {
            if let Some(node) = self.outbound_node(&id) {
                upsert_outbound(model, node);
            }
        }
    }
    pub(crate) fn commit_exit(
        &self,
        profile: MeshProfile,
        current: &crate::model::AppModel,
        group_id: &str,
        active_profile_id: &str,
    ) -> Result<crate::model::AppModel> {
        let _guard = self.profiles_writer.lock();
        let mut profiles = (**self.profiles.load()).clone();
        let saved = profiles
            .iter_mut()
            .find(|p| p.id == profile.id)
            .ok_or_else(|| Error::config("组网配置不存在"))?;
        let mut next = current.clone();
        let node = outbound_node(&profile);
        let node_id = node.id.clone();
        upsert_outbound(&mut next, node);
        if next.node(&node_id).is_none() || !next.can_select_mesh_exit(group_id, &node_id) {
            return Err(Error::config("请选择包含此出口节点的已启用手动出站组"));
        }
        next.select_node(group_id, &node_id);
        next.work_mode = crate::model::WorkMode::Proxy;
        next.updated_at = crate::util::now_unix();
        self.store
            .save_mesh_exit_selection(&profile, &next, active_profile_id)?;
        *saved = profile;
        self.profiles.store(Arc::new(profiles));
        Ok(next)
    }
    pub(crate) fn commit_system_exit(
        &self,
        profile: MeshProfile,
        current: &crate::model::AppModel,
        target: crate::model::MeshExitTarget,
        active_profile_id: &str,
    ) -> Result<crate::model::AppModel> {
        let _guard = self.profiles_writer.lock();
        let mut profiles = (**self.profiles.load()).clone();
        let saved = profiles
            .iter_mut()
            .find(|p| p.id == profile.id)
            .ok_or_else(|| Error::config("组网配置不存在"))?;
        let mut next = current.clone();
        let groups = next.groups.clone();
        upsert_outbound(&mut next, outbound_node(&profile));
        next.groups = groups;
        next.mesh_mode.target = Some(target);
        next.work_mode = crate::model::WorkMode::Mesh;
        next.updated_at = crate::util::now_unix();
        self.store
            .save_mesh_exit_selection(&profile, &next, active_profile_id)?;
        *saved = profile;
        self.profiles.store(Arc::new(profiles));
        Ok(next)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        if self.networks.read().iter().any(|n| {
            n.profile_id == id
                && !matches!(
                    n.phase,
                    super::MeshPhase::Disconnected | super::MeshPhase::Failed
                )
        }) {
            return Err(Error::other("请先断开组网，再删除配置"));
        }
        let _guard = self.profiles_writer.lock();
        let mut profiles = (**self.profiles.load()).clone();
        self.store.delete_mesh_profile(id)?;
        profiles.retain(|p| p.id != id);
        self.profiles.store(Arc::new(profiles));
        Ok(())
    }
    pub(crate) fn forward_edit(
        &self,
        id: &str,
        old: Option<&super::ForwardRule>,
        new: Option<super::ForwardRule>,
    ) -> Result<(super::ForwardRules, super::ForwardRules)> {
        use super::{ForwardRule, ForwardRules};
        let mut profile = self.profile(id)?;
        let original = ForwardRules::from_profile(&profile);
        let mut next = original.clone();
        if let Some(old) = old {
            fn remove<T: PartialEq>(rules: &mut Vec<T>, old: &T) -> Result<()> {
                let index = rules
                    .iter()
                    .position(|r| r == old)
                    .ok_or_else(|| Error::other("这条转发已被更改，请重新打开"))?;
                rules.remove(index);
                Ok(())
            }
            match old {
                ForwardRule::ToMesh(r) => remove(&mut next.local, r)?,
                ForwardRule::ToHost(r) => remove(&mut next.services, r)?,
            }
        }
        match new {
            Some(ForwardRule::ToMesh(r)) => next.local.push(r),
            Some(ForwardRule::ToHost(r)) => next.services.push(r),
            None => {}
        }
        next.assign(&mut profile);
        profile.validate()?;
        Ok((original, next))
    }

    /// The caller holds the mesh operation lock throughout live acknowledgement and persistence.
    pub(crate) async fn apply_forward_edit(
        &self,
        id: &str,
        old: &super::ForwardRules,
        next: &super::ForwardRules,
    ) -> Result<()> {
        if super::ForwardRules::from_profile(&self.profile(id)?) != *old {
            return Err(Error::other("转发列表已变更，请重新选择"));
        }
        let live = self.networks.read().iter().any(|n| {
            n.profile_id == id
                && !matches!(
                    n.phase,
                    super::MeshPhase::Disconnected | super::MeshPhase::Failed
                )
        });
        if live {
            if let Err(e) = self.live_forwards(id, next).await {
                // Also reconcile an unacknowledged request (e.g. a lost reply).
                return self.restore_forwards(id, old, e).await;
            }
        }
        let saved = (|| -> Result<()> {
            let _guard = self.profiles_writer.lock();
            let mut profiles = (**self.profiles.load()).clone();
            let profile = profiles
                .iter_mut()
                .find(|p| p.id == id && super::ForwardRules::from_profile(p) == *old)
                .ok_or_else(|| Error::other("组网配置已变更，请重新选择"))?;
            let mut updated = profile.clone();
            next.assign(&mut updated);
            self.store.save_mesh_profile(&updated)?;
            *profile = updated;
            self.profiles.store(Arc::new(profiles));
            Ok(())
        })();
        if live && let Err(e) = saved {
            return self.restore_forwards(id, old, e).await;
        }
        saved
    }
    async fn restore_forwards(
        &self,
        id: &str,
        rules: &super::ForwardRules,
        cause: Error,
    ) -> Result<()> {
        if self.live_forwards(id, rules).await.is_err() {
            return Err(Error::other(format!(
                "{cause}。未能确认当前监听状态，请重新连接组网"
            )));
        }
        Err(cause)
    }
    async fn live_forwards(&self, profile_id: &str, rules: &super::ForwardRules) -> Result<()> {
        let id = uuid::Uuid::new_v4().to_string();
        self.send(MeshCommand::SetForwards {
            profile_id: profile_id.into(),
            id: id.clone(),
            rules: rules.clone(),
        })
        .await?;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            {
                let networks = self.networks.read();
                let state = networks
                    .iter()
                    .find(|n| n.profile_id == profile_id)
                    .filter(|n| {
                        !matches!(
                            n.phase,
                            super::MeshPhase::Failed | super::MeshPhase::Disconnected
                        )
                    })
                    .ok_or_else(|| Error::other("组网已断开，请重新保存端口转发"))?;
                if let Some(ack) = state.forward_update.as_ref().filter(|r| r.id == id) {
                    return match &ack.error {
                        Some(e) => Err(Error::other(e.clone())),
                        None => Ok(()),
                    };
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(Error::other("等待端口转发更新超时"));
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            self.poll_status().await?;
        }
    }

    /// Does not expose the local node ID through MeshSnapshot or ordinary helper inspection.
    pub(crate) fn trust_session(&self, profile: &str) -> Option<(u64, Option<String>)> {
        let state = self.discovery.read();
        let (_, active) = state.current(profile)?;
        Some((
            active.session.generation,
            active.self_id.as_ref().map(|id| id.0.clone()),
        ))
    }

    pub(super) fn worker_generation(&self, profile_id: &str, generation: u64) -> Option<u64> {
        let state = self.discovery.read();
        let (worker, active) = state.current(profile_id)?;
        (generation == active.session.generation).then_some(worker.worker_generation)
    }

    pub(crate) fn relay_session(
        &self,
        username: &[u8],
        password: &[u8],
    ) -> Option<DiscoverySession> {
        self.discovery.read().authenticated(username, password)
    }

    pub(crate) fn discovery_sessions(&self) -> BTreeMap<String, DiscoverySession> {
        self.discovery
            .read()
            .0
            .values()
            .filter_map(|worker| {
                let active = worker.active.as_ref()?;
                Some((worker.profile.clone(), active.session.clone()))
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn set_trust_test_session(&self, view: MeshRuntimeView, generation: u64) {
        self.trust_test_session
            .store(true, std::sync::atomic::Ordering::Release);
        let mut networks = self.networks.write();
        networks.retain(|net| net.provider != view.provider);
        let mut discovery = self.discovery.write();
        let mut binding = WorkerBinding {
            profile: view.profile_id.clone(),
            worker_generation: generation,
            username: MeshSecret::default(),
            password: MeshSecret::default(),
            active: None,
        };
        let status = ipc::DiscoveryStatus {
            session_generation: generation,
            endpoint: Default::default(),
        };
        if binding.reconcile(&view, &status) {
            if let Some(active) = &mut binding.active {
                active.session.generation = generation;
            }
            discovery.0.insert(view.provider, binding);
        } else {
            discovery.0.remove(&view.provider);
        }
        networks.push(view);
    }

    pub(super) fn request(&self, command: MeshCommand) -> MeshRequest {
        MeshRequest {
            version: PROTOCOL_VERSION,
            owner_pid: std::process::id(),
            session: self.session.clone(),
            command,
        }
    }
    async fn send(&self, command: MeshCommand) -> Result<()> {
        // A delayed Status reply cannot reactivate a session retired by a newer command.
        let _ipc = self.ipc_lock.lock().await;
        self.discovery.write().prepare(&command);
        let request = self.request(command);
        // Serialize Start with the final StopAll, including a start that has not yet returned its first snapshot.
        let start_state = self.start_state.clone();
        let reply = tokio::task::spawn_blocking(move || {
            if matches!(request.command, MeshCommand::Start { .. }) {
                let mut state = start_state.lock();
                if *state == StartState::Closed {
                    return Err(Error::other("应用正在退出"));
                }
                *state = StartState::Started;
                crate::system::privilege::require_current_helper()?;
                return ipc::call(request);
            }
            ipc::call(request)
        })
        .await
        .map_err(|_| Error::other("组网助手任务异常"))??;
        if reply.version != PROTOCOL_VERSION {
            self.discovery.write().0.clear();
            return Err(Error::other("组网助手版本不兼容，请在设置中更新提权助手"));
        }
        *self.helper_executable.write() = reply.helper_executable.filter(|path| {
            std::path::Path::new(path).is_absolute() && !path.chars().any(char::is_control)
        });
        let mut networks = self.networks.write();
        self.discovery
            .write()
            .reconcile(&reply.networks, &reply.discovery);
        *networks = reply.networks;
        Ok(())
    }
    pub(crate) fn profile(&self, id: &str) -> Result<MeshProfile> {
        self.profiles
            .load()
            .iter()
            .find(|p| p.id == id)
            .cloned()
            .ok_or_else(|| Error::config("组网配置不存在"))
    }
    /// Query this exact session even if the last cached status was terminal.
    pub(crate) async fn poll_status(&self) -> Result<()> {
        #[cfg(test)]
        if self
            .trust_test_session
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Ok(());
        }
        self.send(MeshCommand::Status)
            .await
            .inspect_err(|_| self.suspend_discovery())
    }
    fn suspend_discovery(&self) {
        for binding in self.discovery.write().0.values_mut() {
            binding.active = None;
        }
    }
    /// Test legacy helpers before changing any proxy or network state.
    pub(crate) async fn verify_protocol(&self) -> Result<()> {
        tokio::task::spawn_blocking(crate::system::privilege::require_current_helper)
            .await
            .map_err(|_| Error::other("无法确认提权助手版本，请在设置中更新提权助手"))??;
        self.poll_status().await.map_err(|error| {
            Error::other(format!(
                "无法确认提权助手支持当前组网协议，请在设置中更新助手后重试：{error}"
            ))
        })
    }

    pub async fn connect(&self, id: &str, network: &crate::updates::UpdateNetwork) -> Result<()> {
        self.start_profile(self.profile(id)?, network, None).await
    }
    pub(crate) async fn start_profile(
        &self,
        mut profile: MeshProfile,
        _network: &crate::updates::UpdateNetwork,
        expected_exit: Option<&str>,
    ) -> Result<()> {
        let id = profile.id.clone();
        if profile.provider == MeshProvider::Tailscale {
            super::tailscale::verify_binary(&super::tailscale::archive_path(&self.paths))?;
        }
        let binary = (profile.provider == MeshProvider::Tailscale)
            .then(|| super::tailscale::archive_path(&self.paths));
        #[cfg(windows)]
        let driver_archive = super::driver::install(&self.paths, _network).await?;
        #[cfg(not(windows))]
        let driver_archive = std::path::PathBuf::new();
        let taildrop_directory = if profile.provider == MeshProvider::Tailscale {
            let dir = profile.tailscale.effective_taildrop_directory(&self.paths);
            if let Some(raw) = dir.to_str()
                && super::tailscale_options::is_safe_taildrop_path(raw)
            {
                std::fs::create_dir_all(&dir).map_err(|e| crate::error::io_context(&dir, e))?;
                Some(dir)
            } else {
                None
            }
        } else {
            None
        };
        let provider = profile.provider;
        let exit_node = profile.exit_node.clone();
        let exit_bridge = self.exit_bridges.read().get(&id).cloned();
        let credential = || MeshSecret(uuid::Uuid::new_v4().simple().to_string());
        // Never forward inactive manual entries to older helpers.
        if provider == MeshProvider::EasyTier && profile.easytier.auto_remote_subnets {
            profile.remote_subnets.clear();
        }
        self.send(MeshCommand::Start {
            exit_bridge,
            profile,
            tailscale_binary: binary,
            session_generation: new_generation(),
            sync_username: credential(),
            sync_password: credential(),
            sync_port: self.sync_port.load(std::sync::atomic::Ordering::Acquire),
            driver_archive,
            taildrop_directory,
        })
        .await?;
        // A spawned worker is not a started backend. Wait for the startup
        // result so a failed child cannot be followed by a success toast.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            self.poll_status().await?;
            if startup_ready(&self.networks.read(), &id, expected_exit, &exit_node)? {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                self.send(MeshCommand::Stop { provider }).await?;
                return Err(Error::other("组网启动超时，已停止本次连接，请重试"));
            }
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        }
    }
    pub async fn refresh(&self) -> Result<()> {
        self.refresh_with(self.poll_status()).await
    }
    async fn refresh_with(
        &self,
        poll: impl std::future::Future<Output = Result<()>>,
    ) -> Result<()> {
        if self.networks.read().iter().all(|n| {
            matches!(
                n.phase,
                super::MeshPhase::Disconnected | super::MeshPhase::Failed
            )
        }) {
            return Ok(());
        }
        if let Err(error) = poll.await {
            self.suspend_discovery();
            for state in self.networks.write().iter_mut() {
                state.finish(Some("与提权助手失去联系，请检查助手状态".into()));
            }
            return Err(error);
        }
        Ok(())
    }
    pub async fn disconnect(&self, provider: MeshProvider) -> Result<()> {
        self.send(MeshCommand::Stop { provider }).await
    }
    pub async fn logout(&self, provider: MeshProvider) -> Result<()> {
        self.send(MeshCommand::Logout { provider }).await
    }
    pub async fn probe(&self, provider: MeshProvider, ip: String) -> Result<()> {
        self.send(MeshCommand::Probe { provider, ip }).await
    }
    pub async fn send_taildrop(
        &self,
        profile_id: &str,
        transfer_id: &str,
        peer_id: &str,
        files: Vec<std::path::PathBuf>,
    ) -> Result<()> {
        self.send(MeshCommand::SendTaildrop {
            profile_id: profile_id.to_owned(),
            transfer_id: transfer_id.to_owned(),
            peer_id: peer_id.to_owned(),
            files,
        })
        .await
        .map_err(|err| {
            let text = err.to_string();
            if text.contains("请求解析失败")
                || text.contains("请求格式无效")
                || text.contains("不兼容")
            {
                Error::other("请先在「设置 → 提权助手」更新提权助手后再使用 Taildrop 发送功能")
            } else {
                err
            }
        })
    }
    pub async fn cancel_taildrop_send(&self, profile_id: &str, transfer_id: &str) -> Result<()> {
        self.send(MeshCommand::CancelTaildropSend {
            profile_id: profile_id.to_owned(),
            transfer_id: transfer_id.to_owned(),
        })
        .await
    }
    pub async fn cancel_taildrop_receive(
        &self,
        profile_id: &str,
        sender_id: &str,
        file_name: &str,
    ) -> Result<()> {
        self.send(MeshCommand::CancelTaildropReceive {
            profile_id: profile_id.to_owned(),
            sender_id: sender_id.to_owned(),
            file_name: file_name.to_owned(),
        })
        .await
    }
    pub async fn mark_taildrop_read(&self, profile_id: &str) -> Result<()> {
        self.send(MeshCommand::MarkTaildropRead {
            profile_id: profile_id.to_owned(),
        })
        .await
    }
    pub async fn install(&self, network: &crate::updates::UpdateNetwork) -> Result<()> {
        let cancel = tokio_util::sync::CancellationToken::new();
        self.install_with_progress(network, &cancel, |_, _, _| {})
            .await
    }

    pub(crate) async fn install_with_progress(
        &self,
        network: &crate::updates::UpdateNetwork,
        cancel: &tokio_util::sync::CancellationToken,
        on_progress: impl FnMut(u64, Option<u64>, Option<u64>),
    ) -> Result<()> {
        super::tailscale::install_with_progress(&self.paths, network, cancel, on_progress).await?;
        *self.installed.write() = true;
        Ok(())
    }
    pub fn shutdown(&self) {
        self.discovery.write().0.clear();
        let previous = std::mem::replace(&mut *self.start_state.lock(), StartState::Closed);
        if previous == StartState::Started || !self.networks.read().is_empty() {
            let _ = ipc::call_with_timeout(
                self.request(MeshCommand::StopAll),
                std::time::Duration::from_secs(3),
            );
        }
        self.networks.write().clear();
    }

    /// Stops active mesh workers before a helper update/restart without closing
    /// the controller or marking networks as user-stopped, so auto-reconnect
    /// can restore them once the helper is back.
    pub(crate) async fn stop_all_for_helper_change(&self) {
        self.discovery.write().0.clear();
        if !self.networks.read().is_empty() {
            let _ = self.send(MeshCommand::StopAll).await;
            self.networks.write().clear();
        }
    }
}

pub(crate) fn outbound_node(profile: &MeshProfile) -> crate::model::Node {
    let mut node = crate::model::Node::new(
        format!("{} · 出口", profile.name),
        crate::model::Protocol::Socks,
        "127.0.0.1",
        profile.outbound_port,
    );
    node.id = format!("mesh-exit-{}", profile.id);
    node.credentials.username = Some("xrose".into());
    node.credentials.password = Some(profile.outbound_secret.0.clone());
    node.tags = vec!["mesh-exit".into()];
    node
}

/// Install or update the gateway without resetting its group membership.
fn upsert_outbound(model: &mut crate::model::AppModel, mut node: crate::model::Node) {
    if let Some(old) = model.node_mut(&node.id) {
        node.enabled = old.enabled;
        node.sort = old.sort;
        *old = node;
    } else {
        model.add_nodes([node]);
    }
}

/// Install or update the gateway node without auto-joining proxy/auto outbound groups.
pub(crate) fn upsert_outbound_without_groups(
    model: &mut crate::model::AppModel,
    node: crate::model::Node,
) {
    let groups = model.groups.clone();
    upsert_outbound(model, node);
    model.groups = groups;
}

fn startup_ready(
    states: &[MeshRuntimeView],
    id: &str,
    expected_exit: Option<&str>,
    expected_address: &str,
) -> Result<bool> {
    use super::MeshPhase;
    match states.iter().find(|state| state.profile_id == id) {
        Some(state) => match state.phase {
            MeshPhase::Connected => Ok(expected_exit.is_none_or(|expected| {
                state.peers.iter().any(|p| {
                    let matched = p.id == expected
                        || (state.provider == MeshProvider::EasyTier
                            && !expected_address.is_empty()
                            && p.addresses.iter().any(|addr| addr == expected_address));
                    matched && p.online && p.exit_selected && p.offers_exit
                })
            })),
            MeshPhase::NeedsLogin | MeshPhase::NeedsApproval | MeshPhase::AwaitingConfig
                if expected_exit.is_some() =>
            {
                Err(Error::other("请先完成组网设备授权或等待配置下发再切换出口"))
            }
            MeshPhase::NeedsLogin | MeshPhase::NeedsApproval | MeshPhase::AwaitingConfig => {
                Ok(true)
            }
            MeshPhase::Failed => Err(Error::other(
                state.error.clone().unwrap_or_else(|| "组网启动失败".into()),
            )),
            MeshPhase::Disconnected | MeshPhase::Stopping => Err(Error::other("组网启动已中止")),
            MeshPhase::Starting => Ok(false),
        },
        None => Err(Error::other("组网助手未返回本次连接的状态")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_and_trust_sessions_end_before_replacement_and_do_not_recover_from_stale_status() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());
        paths.ensure().unwrap();
        let controller = MeshController::new(paths.clone(), Store::open(&paths).unwrap()).unwrap();
        let profile = "fixture";
        let provider = MeshProvider::Tailscale;
        let net = MeshRuntimeView {
            provider,
            profile_id: profile.into(),
            phase: MeshPhase::Connected,
            dns_suffix: Some("overlay.example".into()),
            ..Default::default()
        };
        controller.networks.write().push(net.clone());
        let start = |worker_generation, login: &str| {
            controller.discovery.write().prepare(&MeshCommand::Start {
                profile: MeshProfile {
                    provider,
                    id: profile.into(),
                    ..Default::default()
                },
                session_generation: worker_generation,
                sync_port: 19090,
                sync_username: MeshSecret(login.into()),
                sync_password: MeshSecret("fixture-secret".into()),
                driver_archive: Default::default(),
                taildrop_directory: None,
                tailscale_binary: None,
                exit_bridge: None,
            });
        };
        let status = |worker_generation, revision, id: Option<&str>| {
            controller.discovery.write().reconcile(
                std::slice::from_ref(&net),
                &[(
                    profile.into(),
                    ipc::DiscoveryStatus {
                        session_generation: worker_generation,
                        endpoint: ipc::EndpointIdentity {
                            self_id: id.map(|v| MeshSecret(v.into())),
                            revision,
                            ..Default::default()
                        },
                    },
                )]
                .into(),
            );
        };
        let relay = |user: &str| controller.relay_session(user.as_bytes(), b"fixture-secret");
        start(10, "first");
        assert!(relay("first").is_none());
        status(10, 0, Some("fixture-private-self"));
        let old = relay("first").unwrap();
        assert!(relay("xrose").is_none());
        assert!(controller.relay_session(b"first", b"wrong").is_none());
        assert_eq!(
            controller.trust_session(profile),
            Some((old.generation, Some("fixture-private-self".into())))
        );
        assert_eq!(
            controller.worker_generation(profile, old.generation),
            Some(10)
        );
        assert!(
            !serde_json::to_string(&controller.snapshot())
                .unwrap()
                .contains("fixture-private-self")
        );
        status(10, 1, None);
        assert!(old.stopped.is_cancelled());
        assert!(controller.trust_session(profile).is_none());
        status(10, 2, Some("fixture-private-self"));
        let resumed = relay("first").unwrap();
        assert_ne!(resumed.generation, old.generation);
        assert_eq!(controller.worker_generation(profile, old.generation), None);
        start(20, "second");
        assert!(resumed.stopped.is_cancelled());
        assert!(relay("first").is_none());
        status(20, 0, Some("fixture-private-self"));
        let second = relay("second").unwrap();
        assert_ne!(resumed.generation, second.generation);
        controller
            .discovery
            .write()
            .prepare(&MeshCommand::Stop { provider });
        assert!(second.stopped.is_cancelled());
        status(20, 0, Some("fixture-private-self"));
        assert!(relay("second").is_none());
        assert!(controller.trust_session(profile).is_none());
    }

    #[test]
    fn easytier_reconnect_and_helper_loss_cancel_old_generations() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());
        paths.ensure().unwrap();
        let controller = MeshController::new(paths.clone(), Store::open(&paths).unwrap()).unwrap();
        let mut net = MeshRuntimeView {
            profile_id: "overlay".into(),
            phase: MeshPhase::Connected,
            ..Default::default()
        };
        controller.set_trust_test_session(net.clone(), 1);
        let previous = controller.discovery_sessions().remove("overlay").unwrap();
        controller.suspend_discovery();
        assert!(previous.stopped.is_cancelled());
        assert!(controller.trust_session("overlay").is_none());
        controller.set_trust_test_session(net.clone(), 2);
        assert_eq!(controller.trust_session("overlay"), Some((2, None)));
        net.phase = MeshPhase::Disconnected;
        controller.set_trust_test_session(net, 3);
        assert!(controller.trust_session("overlay").is_none());
    }

    #[test]
    fn snapshot_lists_only_saved_profiles_and_stays_empty_after_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());
        paths.ensure().unwrap();
        let open = || MeshController::new(paths.clone(), Store::open(&paths).unwrap()).unwrap();
        let controller = open();
        let initial = controller.snapshot();
        assert!(initial.profiles.is_empty());
        assert!(initial.networks.is_empty());

        let id = controller
            .save(MeshProfile {
                provider: MeshProvider::Tailscale,
                ..Default::default()
            })
            .unwrap();
        drop(controller);
        let controller = open();
        let saved = controller.snapshot();
        assert_eq!(saved.profiles.len(), 1);
        assert_eq!(saved.profiles[0].id, id);
        assert!(saved.networks.is_empty());
        controller.delete(&id).unwrap();
        drop(controller);
        let reopened = open().snapshot();
        assert!(reopened.profiles.is_empty());
        assert!(reopened.networks.is_empty());
    }

    #[test]
    fn connection_waits_for_backend_and_propagates_startup_failure() {
        use super::super::MeshPhase;
        let mut state = MeshRuntimeView {
            profile_id: "requested".into(),
            phase: MeshPhase::Starting,
            ..Default::default()
        };
        assert!(!startup_ready(&[state.clone()], "requested", None, "").unwrap());
        state.phase = MeshPhase::NeedsLogin;
        assert!(startup_ready(&[state.clone()], "requested", None, "").unwrap());
        state.phase = MeshPhase::Connected;
        assert!(startup_ready(&[state.clone()], "requested", None, "").unwrap());
        state.phase = MeshPhase::Failed;
        state.error = Some("模拟组件提前退出".into());
        assert!(
            startup_ready(&[state], "requested", None, "")
                .unwrap_err()
                .to_string()
                .contains("模拟组件提前退出")
        );
        assert!(startup_ready(&[], "requested", None, "").is_err());
    }

    #[test]
    fn switch_waits_for_the_chosen_peer_and_saves_both_profiles_together() {
        use crate::mesh::{MeshPeer, MeshPhase};
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());
        paths.ensure().unwrap();
        let store = Store::open(&paths).unwrap();
        let controller = MeshController::new(paths, store.clone()).unwrap();
        let id = controller
            .save(MeshProfile {
                provider: MeshProvider::Tailscale,
                ..Default::default()
            })
            .unwrap();
        let old = controller.profile(&id).unwrap();
        let mut state = MeshRuntimeView {
            profile_id: id.clone(),
            provider: MeshProvider::Tailscale,
            phase: MeshPhase::Connected,
            peers: vec![MeshPeer {
                id: "chosen".into(),
                online: true,
                offers_exit: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(!startup_ready(std::slice::from_ref(&state), &id, Some("chosen"), "").unwrap());
        state.peers[0].exit_selected = true;
        assert!(!startup_ready(std::slice::from_ref(&state), &id, Some("different"), "").unwrap());
        assert!(startup_ready(std::slice::from_ref(&state), &id, Some("chosen"), "").unwrap());
        state.peers[0].online = false;
        assert!(!startup_ready(&[state], &id, Some("chosen"), "").unwrap());

        let easytier_state = MeshRuntimeView {
            profile_id: id.clone(),
            provider: MeshProvider::EasyTier,
            phase: MeshPhase::Connected,
            peers: vec![MeshPeer {
                id: "9009".into(),
                addresses: vec!["192.0.2.8".into()],
                online: true,
                offers_exit: true,
                exit_selected: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(
            startup_ready(&[easytier_state], &id, Some("1001"), "192.0.2.8").unwrap(),
            "EasyTier startup should accept a rotated peer_id matching the configured exit IP"
        );

        let mut model = crate::model::AppModel::default();
        let ordinary = crate::model::Node::new(
            "ordinary",
            crate::model::Protocol::Socks,
            "example.test",
            1080,
        );
        model.add_nodes([ordinary.clone()]);
        let mut group =
            crate::model::OutboundGroup::new("测速组", crate::model::GroupKind::UrlTest);
        group.id = "auto".into();
        group.members = vec![ordinary.id.clone()];
        model.groups.push(group);
        let active = store.save_active_profile(&model).unwrap();
        let next = MeshProfile {
            exit_node: "100.64.0.2".into(),
            outbound_port: 19081,
            ..old.clone()
        };
        for (group, profile) in [("auto", active.as_str()), ("proxy", "stale-profile")] {
            assert!(
                controller
                    .commit_exit(next.clone(), &model, group, profile)
                    .is_err()
            );
            assert_eq!(model.nodes.len(), 1);
            assert_eq!(store.mesh_profiles().unwrap()[0], old);
        }
        let gateway = format!("mesh-exit-{id}");
        model = controller
            .commit_exit(next.clone(), &model, "proxy", &active)
            .unwrap();
        let next = MeshProfile {
            exit_node: "100.64.0.3".into(),
            ..next
        };
        model = controller
            .commit_exit(next.clone(), &model, "proxy", &active)
            .unwrap();
        assert_eq!(model.nodes.len(), 2);
        assert_eq!(store.mesh_profiles().unwrap()[0], next);
        let saved = store.load_profile(&active).unwrap().unwrap().model;
        assert_eq!(saved.work_mode, crate::model::WorkMode::Proxy);
        assert_eq!(saved.group("proxy").unwrap().active_node(), Some(&gateway));
        assert_eq!(saved.node(&gateway).unwrap().port, 19081);
        assert!(model.select_node("proxy", &ordinary.id));
    }

    #[tokio::test]
    async fn disconnected_forward_edits_preserve_profile_and_reject_stale_rules() {
        use super::super::PortForward;
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());
        paths.ensure().unwrap();
        let store = Store::open(&paths).unwrap();
        let controller = MeshController::new(paths, store.clone()).unwrap();
        let id = controller
            .save(MeshProfile {
                provider: MeshProvider::Tailscale,
                hostname: "fixture".into(),
                ..Default::default()
            })
            .unwrap();
        let original = controller.profile(&id).unwrap();
        let mut published = original.clone();
        published
            .service_forwards
            .push(super::super::ServiceForward {
                protocol: super::super::ForwardProtocol::Tcp,
                port: 18080,
                target: "127.0.0.1:8080".parse().unwrap(),
                http: None,
            });
        controller.networks.write().push(MeshRuntimeView {
            profile_id: id.clone(),
            phase: super::super::MeshPhase::Connected,
            ..Default::default()
        });
        assert!(controller.save(published).is_err());
        assert_eq!(controller.profile(&id).unwrap(), original);
        controller.networks.write().clear();
        let tcp = super::super::ForwardRule::ToMesh(
            PortForward::parse("tcp://127.0.0.1:15000/192.0.2.2:80").unwrap(),
        );
        let udp = super::super::ForwardRule::ToMesh(
            PortForward::parse("udp://127.0.0.1:15000/192.0.2.2:53").unwrap(),
        );
        let (old, next) = controller
            .forward_edit(&id, None, Some(tcp.clone()))
            .unwrap();
        controller
            .apply_forward_edit(&id, &old, &next)
            .await
            .unwrap();
        let (_, both) = controller
            .forward_edit(&id, None, Some(udp.clone()))
            .unwrap();
        controller
            .apply_forward_edit(&id, &next, &both)
            .await
            .unwrap();
        assert!(
            controller
                .apply_forward_edit(&id, &next, &super::super::ForwardRules::default())
                .await
                .is_err()
        );
        assert!(
            controller
                .forward_edit(&id, Some(&udp), Some(tcp.clone()))
                .is_err()
        );
        assert_eq!(store.mesh_profiles().unwrap()[0].port_forwards, both.local);
        let (old, next) = controller.forward_edit(&id, Some(&tcp), None).unwrap();
        controller
            .apply_forward_edit(&id, &old, &next)
            .await
            .unwrap();
        assert!(controller.forward_edit(&id, Some(&tcp), None).is_err());
        let (old, next) = controller.forward_edit(&id, Some(&udp), None).unwrap();
        controller
            .apply_forward_edit(&id, &old, &next)
            .await
            .unwrap();
        // A single edit can change direction and persist both lists together.
        let service = super::super::ForwardRule::ToHost(super::super::ServiceForward {
            protocol: super::super::ForwardProtocol::Tcp,
            port: 18080,
            target: "127.0.0.1:8080".parse().unwrap(),
            http: None,
        });
        let (old, next) = controller
            .forward_edit(&id, None, Some(service.clone()))
            .unwrap();
        controller
            .apply_forward_edit(&id, &old, &next)
            .await
            .unwrap();
        let (old, next) = controller
            .forward_edit(&id, Some(&service), Some(tcp.clone()))
            .unwrap();
        assert!(next.services.is_empty());
        assert_eq!(next.local.len(), 1);
        controller
            .apply_forward_edit(&id, &old, &next)
            .await
            .unwrap();
        assert!(controller.forward_edit(&id, Some(&service), None).is_err());
        let (old, next) = controller.forward_edit(&id, Some(&tcp), None).unwrap();
        controller
            .apply_forward_edit(&id, &old, &next)
            .await
            .unwrap();
        assert_eq!(store.mesh_profiles().unwrap(), vec![original]);
    }

    #[tokio::test]
    async fn helper_loss_fails_connections_clears_login_and_stops_polling() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());
        paths.ensure().unwrap();
        let controller = MeshController::new(paths.clone(), Store::open(&paths).unwrap()).unwrap();
        *controller.networks.write() = vec![MeshRuntimeView {
            phase: super::super::MeshPhase::NeedsLogin,
            login_url: Some("https://example.test/private-login".into()),
            routes: vec!["192.0.2.0/24".into()],
            peers: vec![super::super::MeshPeer {
                online: true,
                ..Default::default()
            }],
            ..Default::default()
        }];
        assert!(
            controller
                .refresh_with(async { Err(Error::other("模拟助手失联")) })
                .await
                .is_err()
        );
        let state = &controller.snapshot().networks[0];
        assert_eq!(state.phase, super::super::MeshPhase::Failed);
        assert!(state.login_url.is_none());
        assert!(state.routes.is_empty() && state.peers.is_empty());
        assert!(state.error.as_ref().unwrap().contains("失去联系"));
        let polled = std::cell::Cell::new(false);
        controller
            .refresh_with(async {
                polled.set(true);
                Err(Error::other("不应再次轮询"))
            })
            .await
            .unwrap();
        assert!(!polled.get());
    }

    #[test]
    fn saves_preserves_and_clears_tailscale_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());
        paths.ensure().unwrap();
        let store = Store::open(&paths).unwrap();
        let controller = MeshController::new(paths, store).unwrap();
        let profile = MeshProfile {
            provider: MeshProvider::Tailscale,
            tailscale: super::super::TailscaleOptions {
                auth_key: MeshSecret("tskey-auth-fixture-1".into()),
                control_proxy: MeshSecret("socks5://127.0.0.1:1080".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        let id = controller.save(profile).unwrap();

        let keep_profile = MeshProfile {
            id: id.clone(),
            provider: MeshProvider::Tailscale,
            tailscale: super::super::TailscaleOptions {
                ephemeral: true,
                ..Default::default()
            },
            ..Default::default()
        };
        controller.save(keep_profile).unwrap();
        let stored = controller.profile(&id).unwrap();
        assert!(stored.tailscale.ephemeral);
        assert_eq!(stored.tailscale.auth_key.0, "tskey-auth-fixture-1");
        assert_eq!(stored.tailscale.control_proxy.0, "socks5://127.0.0.1:1080");

        let clear_profile = MeshProfile {
            id: id.clone(),
            provider: MeshProvider::Tailscale,
            tailscale: super::super::TailscaleOptions {
                clear_auth_key: true,
                clear_control_proxy: true,
                ..Default::default()
            },
            ..Default::default()
        };
        controller.save(clear_profile).unwrap();
        let cleared = controller.profile(&id).unwrap();
        assert!(cleared.tailscale.auth_key.0.is_empty());
        assert!(cleared.tailscale.control_proxy.0.is_empty());
        assert!(!cleared.tailscale.clear_auth_key);
        assert!(!cleared.tailscale.clear_control_proxy);
    }

    #[test]
    fn saves_generates_and_preserves_easytier_secure_mode_acl_and_portal_config() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());
        paths.ensure().unwrap();
        let store = Store::open(&paths).unwrap();
        let controller = MeshController::new(paths, store).unwrap();

        let profile = MeshProfile {
            provider: MeshProvider::EasyTier,
            network_name: "fixture-mesh".into(),
            network_secret: MeshSecret("fixture-net-secret".into()),
            peers: vec!["tcp://192.0.2.1:11010".into()],
            ipv4: "10.126.126.2/24".into(),
            advertised_subnets: vec!["192.168.50.0/24".into()],
            easytier: super::super::EasyTierOptions {
                vpn_portal: super::super::EasyTierVpnPortal {
                    enabled: true,
                    wireguard_listen: "203.0.113.10:22022".into(),
                    client_cidr: "10.14.14.0/24".into(),
                },
                secure_mode: super::super::EasyTierSecureMode {
                    enabled: true,
                    ..Default::default()
                },
                acl: super::super::EasyTierAcl {
                    groups: vec![super::super::EasyTierAclGroup {
                        name: "ops".into(),
                        secret: MeshSecret("ops-secret-fixture".into()),
                        member: true,
                    }],
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let id = controller.save(profile).unwrap();
        let saved = controller.profile(&id).unwrap();
        let generated_key = saved.easytier.secure_mode.private_key.0.clone();
        assert!(!generated_key.is_empty());
        let view = saved.summary();
        assert!(view.easytier.secure_mode.public_key.is_some());

        let mut keep = saved.clone();
        keep.easytier.secure_mode.private_key = MeshSecret::default();
        keep.easytier.acl.groups[0].secret = MeshSecret::default();
        controller.save(keep).unwrap();
        let kept = controller.profile(&id).unwrap();
        assert_eq!(kept.easytier.secure_mode.private_key.0, generated_key);
        assert_eq!(kept.easytier.acl.groups[0].secret.0, "ops-secret-fixture");

        let mut cleared = kept.clone();
        cleared.easytier.secure_mode.enabled = false;
        cleared.easytier.secure_mode.clear_private_key = true;
        cleared.easytier.secure_mode.private_key = MeshSecret::default();
        controller.save(cleared).unwrap();
        let after_clear = controller.profile(&id).unwrap();
        assert!(after_clear.easytier.secure_mode.private_key.0.is_empty());

        let wg_conf = controller.vpn_portal_client_config(&id).unwrap();
        assert!(wg_conf.contains("[Interface]"));
        assert!(wg_conf.contains("PrivateKey = "));
        assert!(wg_conf.contains("Address = 10.14.14.1/32"));
        assert!(wg_conf.contains("AllowedIPs = "));
        assert!(wg_conf.contains("10.14.14.0/24"));
        assert!(wg_conf.contains("192.168.50.0/24"));
        assert!(wg_conf.contains("Endpoint = 203.0.113.10:22022"));
    }

    #[test]
    fn config_server_save_generates_machine_id_preserves_username_and_startup_ready_accepts_awaiting()
     {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());
        paths.ensure().unwrap();
        let controller = MeshController::new(paths.clone(), Store::open(&paths).unwrap()).unwrap();

        let profile = MeshProfile {
            name: "Web 托管测试".into(),
            provider: MeshProvider::EasyTier,
            easytier: super::super::EasyTierOptions {
                config_server: super::super::EasyTierConfigServer {
                    enabled: true,
                    server_url: String::new(),
                    username: MeshSecret("fixture-web-user".into()),
                    machine_id: String::new(),
                    clear_username: false,
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let id = controller.save(profile).unwrap();
        let saved = controller.profile(&id).unwrap();
        assert!(uuid::Uuid::parse_str(&saved.easytier.config_server.machine_id).is_ok());
        assert_eq!(saved.easytier.config_server.username.0, "fixture-web-user");
        assert!(controller.vpn_portal_client_config(&id).is_err());

        // Blank username on re-save preserves existing encrypted credential.
        let mut keep = saved.clone();
        keep.easytier.config_server.username = MeshSecret::default();
        controller.save(keep).unwrap();
        let kept = controller.profile(&id).unwrap();
        assert_eq!(kept.easytier.config_server.username.0, "fixture-web-user");
        assert_eq!(
            kept.easytier.config_server.machine_id,
            saved.easytier.config_server.machine_id
        );

        // Clearing username while enabled must fail validation.
        let mut cleared = kept.clone();
        cleared.easytier.config_server.clear_username = true;
        cleared.easytier.config_server.username = MeshSecret::default();
        assert!(controller.save(cleared).is_err());

        // AwaitingConfig counts as startup-ready for connect, but not for exit takeover.
        let waiting = vec![MeshRuntimeView {
            profile_id: id.clone(),
            provider: MeshProvider::EasyTier,
            phase: MeshPhase::AwaitingConfig,
            ..Default::default()
        }];
        assert!(startup_ready(&waiting, &id, None, "").unwrap());
        assert!(startup_ready(&waiting, &id, Some("peer-1"), "").is_err());
    }
}
