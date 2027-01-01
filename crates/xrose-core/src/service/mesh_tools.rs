//! Mesh quick SSH terminal launch, per-device preferences, and TailRemote actions.

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use super::{AppService, Error, OpKind, Result, ToastLevel, mesh_trust::TrustView};
use crate::mesh::controller::DiscoverySession;
use crate::mesh::{
    HttpRewrite, MeshPeer, MeshPeerPrefs, MeshPhase, MeshProvider, MeshRuntimeView, MeshSnapshot,
    peer_pref_key,
};
use crate::tasks::TaskKind;
use crate::{system::terminal, tailremote};
use parking_lot::Mutex;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio_util::task::AbortOnDropHandle;

const MAX_TAILREMOTE_BRIDGES: usize = 32;

struct ActiveTailRemoteBridge {
    local_port: u16,
    generation: u64,
    origin: String,
    created_seq: u64,
    task: AbortOnDropHandle<()>,
}

/// Manages on-demand local `127.0.0.1` HTTP bridges for non-TLS TailRemote peers
/// so browsers open them in a Secure Context without multi-peer cookie collisions.
#[derive(Default)]
pub(super) struct TailRemoteBridgeManager {
    bridges: Mutex<HashMap<(String, String, SocketAddr), ActiveTailRemoteBridge>>,
    seq: std::sync::atomic::AtomicU64,
}

impl TailRemoteBridgeManager {
    async fn ensure_bridge(
        &self,
        session: DiscoverySession,
        peer_id: &str,
        target: SocketAddr,
        origin: &str,
        valid: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<u16> {
        let DiscoverySession {
            profile,
            generation,
            stopped,
        } = session;
        let key = (profile, peer_id.to_owned(), target);
        let reusable = |existing: &ActiveTailRemoteBridge| {
            existing.generation == generation
                && existing.origin == origin
                && !existing.task.is_finished()
        };
        if stopped.is_cancelled() || !valid() {
            return Err(Error::other("远程桌面目标已变化，请重新确认"));
        }
        if let Some(existing) = self.bridges.lock().get(&key).filter(|b| reusable(b)) {
            return Ok(existing.local_port);
        }

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| Error::other("无法创建本地远程桌面桥接端口"))?;
        let local_port = listener
            .local_addr()
            .map_err(|_| Error::other("无法读取本地远程桌面桥接端口"))?
            .port();

        if stopped.is_cancelled() || !valid() {
            return Err(Error::other("远程桌面目标已变化，请重新确认"));
        }
        let mut bridges = self.bridges.lock();
        bridges.retain(|_, entry| !entry.task.is_finished());
        if let Some(existing) = bridges.get(&key).filter(|b| reusable(b)) {
            return Ok(existing.local_port);
        }
        if !bridges.contains_key(&key) && bridges.len() >= MAX_TAILREMOTE_BRIDGES {
            if let Some(oldest_key) = bridges
                .iter()
                .min_by_key(|(_, entry)| entry.created_seq)
                .map(|(k, _)| k.clone())
            {
                bridges.remove(&oldest_key);
            }
        }
        let rewrite = HttpRewrite {
            upstream_tls: false,
            tls_insecure: false,
            host: target.to_string(),
            rewrite_origin: true,
            isolate_cookies: true,
            ..Default::default()
        };
        // Cookies must not survive a different site, address, or worker.
        let scope = uuid::Uuid::new_v4().simple().to_string();
        let task = tokio::spawn(async move {
            let serve =
                crate::mesh::http_rewrite::serve_http_bridge(listener, target, rewrite, scope);
            tokio::select! {
                biased;
                _ = stopped.cancelled() => {},
                _ = async { while valid() { tokio::time::sleep(Duration::from_secs(2)).await; } } => {},
                _ = serve => {},
            }
        });
        let created_seq = self.seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        bridges.insert(
            key,
            ActiveTailRemoteBridge {
                local_port,
                generation,
                origin: origin.to_owned(),
                created_seq,
                task: AbortOnDropHandle::new(task),
            },
        );
        Ok(local_port)
    }

    pub(super) fn clear_peer(&self, profile: &str, peer: &str) {
        self.bridges
            .lock()
            .retain(|(network, device, _), _| network != profile || device != peer);
    }

    pub(super) fn clear_all(&self) {
        self.bridges.lock().clear();
    }
}

type PeerPrefs = BTreeMap<String, MeshPeerPrefs>;

fn sanitize_prefs(prefs: &mut MeshPeerPrefs) {
    prefs.ssh_user = terminal::validate_ssh_user(&prefs.ssh_user)
        .ok()
        .flatten()
        .unwrap_or_default();
    prefs.ssh_port = terminal::effective_port(prefs.ssh_port);
    prefs.tailremote_url = tailremote::host_origin(&prefs.tailremote_url).unwrap_or_default();
}

fn non_default(prefs: &MeshPeerPrefs) -> bool {
    !prefs.ssh_user.is_empty() || prefs.ssh_port != 22 || !prefs.tailremote_url.is_empty()
}

/// Old versions accepted arbitrary URLs, including login links. Never return
/// those to a caller, even when encrypted writeback fails (retry next launch).
pub(super) fn load_peer_prefs(store: &crate::storage::Store) -> PeerPrefs {
    let Ok(mut prefs) = store.mesh_peer_prefs() else {
        return PeerPrefs::new();
    };
    let mut changed = false;
    prefs.retain(|_, entry| {
        let old = entry.clone();
        sanitize_prefs(entry);
        let keep = non_default(entry);
        changed |= !keep || *entry != old;
        keep
    });
    if changed {
        let _ = store.save_mesh_peer_prefs(&prefs);
    }
    prefs
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LaunchKind {
    Ssh,
    Desktop,
}

#[derive(PartialEq, Eq)]
struct LaunchBinding {
    kind: LaunchKind,
    profile: String,
    network: String,
    provider: MeshProvider,
    session: (u64, Option<String>),
    suffix: Option<String>,
    peer: String,
    records: Vec<(String, bool)>,
    name: String,
    addresses: Vec<String>,
    tailscale_ssh: bool,
    discovery: Option<(u16, bool)>,
    destination: String,
    bridge: Option<SocketAddr>,
}

/// Immutable local review, never reconstructed from UI values or sent over
/// the wire. Consuming the handle precludes a second launch from that dialog.
pub struct MeshLaunchTarget {
    binding: LaunchBinding,
    created: Instant,
}

impl MeshLaunchTarget {
    pub fn network(&self) -> &str {
        &self.binding.network
    }
    pub fn peer_name(&self) -> &str {
        &self.binding.name
    }
    pub fn destination(&self) -> &str {
        &self.binding.destination
    }
    pub fn tailscale_ssh(&self) -> bool {
        self.binding.tailscale_ssh
    }
    pub fn bridge(&self) -> Option<SocketAddr> {
        self.binding.bridge
    }

    fn check(&self, current: &LaunchBinding, approved: Instant) -> Result<()> {
        if self.binding != *current
            || approved.saturating_duration_since(self.created) >= Duration::from_secs(120)
            || approved.elapsed() >= Duration::from_secs(30)
        {
            return Err(Error::other("目标已变化或确认已过期，请重新核对后再打开"));
        }
        Ok(())
    }
}

fn peer_host(net: &MeshRuntimeView, peer: &MeshPeer) -> Result<String> {
    // Only prefer a Tailscale DNS name when it belongs to this network.
    let name = peer.name.trim_end_matches('.').to_ascii_lowercase();
    if net.provider == MeshProvider::Tailscale
        && let Some(suffix) = net.dns_suffix.as_deref().filter(|s| !s.is_empty())
        && name.ends_with(&format!(
            ".{}",
            suffix.trim_end_matches('.').to_ascii_lowercase()
        ))
        && let Ok(host) = terminal::validate_ssh_host(&name)
    {
        return Ok(host);
    }
    peer.dial_address(net.provider)
        .map(|ip| ip.to_string())
        .ok_or_else(|| Error::other("目标设备暂无可用的虚拟地址或域名"))
}

fn desktop_site(
    net: &MeshRuntimeView,
    peer: &MeshPeer,
    host: &str,
    custom: &str,
    discovery: Option<(u16, bool)>,
) -> Result<(String, Option<SocketAddr>)> {
    let (port, direct) = discovery
        .map(|(p, d)| (Some(p), d))
        .unwrap_or((None, net.provider == MeshProvider::EasyTier));
    let origin = tailremote::build_peer_url(custom, host, port, direct)?;
    let invalid = || Error::config("远程桌面站点与目标设备不符，请重新设置该设备的访问地址");
    let parsed = url::Url::parse(&origin).map_err(|_| invalid())?;
    let target = match parsed.host().ok_or_else(invalid)? {
        url::Host::Ipv4(ip) => Some(IpAddr::V4(ip)),
        url::Host::Ipv6(ip) => Some(IpAddr::V6(ip)),
        url::Host::Domain(domain) if domain.eq_ignore_ascii_case(host) => None,
        _ => return Err(invalid()),
    };
    if let Some(ip) = target
        && !peer
            .addresses
            .iter()
            .any(|addr| addr.parse::<IpAddr>() == Ok(ip))
    {
        return Err(invalid());
    }
    // Plain HTTP is bridged only to a concrete address of the reviewed peer.
    // Never resolve an arbitrary host or silently substitute another site.
    let bridge = if parsed.scheme() == "http" {
        let ip = target
            .or_else(|| peer.dial_address(net.provider))
            .ok_or_else(invalid)?;
        Some(SocketAddr::new(
            ip,
            parsed.port_or_known_default().ok_or_else(invalid)?,
        ))
    } else {
        None
    };
    Ok((origin, bridge))
}

// A locator can disqualify a stale or blocked selection, never prove identity
// or authorize an external login. Native authentication remains mandatory.
fn external_records(
    trust: &TrustView,
    profile: &str,
    peer: &str,
    live_peer: Option<(MeshProvider, &[String])>,
) -> Result<Vec<(String, bool)>> {
    if trust.error.is_some() {
        return Err(Error::other("无法核对已阻止的设备，请先修复设备信任库"));
    }
    let mut records = Vec::new();
    for d in trust.devices.iter().filter(|d| {
        d.profile == profile
            && ((!peer.is_empty() && d.peer == peer)
                || live_peer.is_some_and(|(provider, addresses)| {
                    provider == MeshProvider::EasyTier
                        && !d.locator.is_empty()
                        && addresses.iter().any(|a| d.locator.contains(a))
                }))
    }) {
        if d.blocked {
            return Err(Error::other("此设备已被阻止，请在设备权限中核对"));
        }
        records.push((d.id.clone(), d.confirmed));
    }
    Ok(records)
}

fn resolve_binding(
    mesh: &MeshSnapshot,
    trust: &TrustView,
    profile: &str,
    peer_id: &str,
    session: (u64, Option<String>),
    kind: LaunchKind,
    prefs: &MeshPeerPrefs,
) -> Result<LaunchBinding> {
    external_records(trust, profile, peer_id, None)?;
    let net = mesh
        .networks
        .iter()
        .find(|n| n.profile_id == profile && n.phase == MeshPhase::Connected)
        .ok_or_else(|| Error::other("请先连接对应组网后再操作"))?;
    let network = mesh
        .profiles
        .iter()
        .find(|p| p.id == profile && p.provider == net.provider)
        .ok_or_else(|| Error::other("组网配置已变化，请重新选择"))?;
    let mut matches = net
        .peers
        .iter()
        .filter(|p| !peer_id.is_empty() && p.id == peer_id);
    let peer = matches
        .next()
        .filter(|p| p.online)
        .ok_or_else(|| Error::other("目标设备当前不在线"))?;
    if matches.next().is_some() {
        return Err(Error::other("目标设备不唯一，请刷新设备列表"));
    }
    let records = external_records(
        trust,
        profile,
        peer_id,
        Some((net.provider, &peer.addresses)),
    )?;
    let host = peer_host(net, peer)?;
    let discovery = peer
        .xrose
        .as_ref()
        .and_then(|x| x.tailremote_port.map(|port| (port, x.tailremote_direct)));
    let (destination, bridge) = match kind {
        LaunchKind::Ssh => (host, None),
        LaunchKind::Desktop => desktop_site(net, peer, &host, &prefs.tailremote_url, discovery)?,
    };
    Ok(LaunchBinding {
        kind,
        profile: profile.to_owned(),
        provider: net.provider,
        session,
        suffix: net.dns_suffix.clone(),
        network: format!("{} · {}", network.name, net.provider.label()),
        peer: peer_id.to_owned(),
        records,
        name: peer.name.clone(),
        addresses: peer.addresses.clone(),
        tailscale_ssh: net.provider == MeshProvider::Tailscale && peer.tailscale_ssh,
        discovery: if kind == LaunchKind::Desktop {
            discovery
        } else {
            None
        },
        destination,
        bridge,
    })
}

impl AppService {
    /// Prefill is deliberately separate from both a launch and a grant.
    pub fn mesh_peer_prefill(&self, profile: &str, peer: &str) -> MeshPeerPrefs {
        let mut prefs = self
            .inner
            .mesh
            .with_peer_prefs_read(|map| map.get(&peer_pref_key(profile, peer)).cloned())
            .unwrap_or_default();
        sanitize_prefs(&mut prefs);
        prefs
    }

    fn update_peer_prefs(
        &self,
        profile: &str,
        peer: &str,
        update: impl FnOnce(&mut MeshPeerPrefs),
    ) -> Result<()> {
        self.inner.mesh.with_peer_prefs_mut(|map| {
            let mut next = map.clone();
            let key = peer_pref_key(profile, peer);
            let entry = next.entry(key.clone()).or_default();
            update(entry);
            sanitize_prefs(entry);
            if !non_default(entry) {
                next.remove(&key);
            }
            self.inner
                .store
                .save_mesh_peer_prefs(&next)
                .map_err(|_| Error::other("连接偏好未保存，请检查数据目录权限后重试"))?;
            *map = next;
            Ok::<(), Error>(())
        })?;
        self.publish_mesh_view();
        Ok(())
    }

    pub fn save_mesh_ssh_prefs(
        &self,
        profile: &str,
        peer: &str,
        user: &str,
        port: u16,
    ) -> Result<()> {
        let user = terminal::validate_ssh_user(user)?.unwrap_or_default();
        self.update_peer_prefs(profile, peer, |entry| {
            entry.ssh_user = user;
            entry.ssh_port = terminal::effective_port(port);
        })
    }

    pub fn save_mesh_desktop_prefs(&self, profile: &str, peer: &str, url: &str) -> Result<()> {
        let site = if url.is_empty() {
            String::new()
        } else {
            tailremote::host_origin(url).ok_or_else(|| {
                Error::config("请仅填写 HTTP 或 HTTPS 站点和端口，不含登录信息、路径或参数")
            })?
        };
        self.update_peer_prefs(profile, peer, |entry| entry.tailremote_url = site)?;
        self.inner
            .mesh
            .tailremote_bridges()
            .clear_peer(profile, peer);
        Ok(())
    }

    fn launch_binding(&self, profile: &str, peer: &str, kind: LaunchKind) -> Result<LaunchBinding> {
        let unavailable = || Error::other("组网连接已变化，请重新选择目标设备");
        let session = self
            .inner
            .mesh
            .controller()
            .trust_session(profile)
            .ok_or_else(unavailable)?;
        let mut mesh = self.inner.mesh.controller().snapshot();
        self.annotate_peers(&mut mesh);
        let prefs = self.mesh_peer_prefill(profile, peer);
        if self
            .inner
            .shutting_down
            .load(std::sync::atomic::Ordering::Acquire)
            || self.inner.mesh.controller().trust_session(profile).as_ref() != Some(&session)
        {
            return Err(unavailable());
        }
        resolve_binding(
            &mesh,
            &self.inner.mesh.trust().devices_for_mesh(&mesh),
            profile,
            peer,
            session,
            kind,
            &prefs,
        )
    }

    pub fn mesh_ssh_target(&self, profile: &str, peer: &str) -> Result<MeshLaunchTarget> {
        Ok(MeshLaunchTarget {
            binding: self.launch_binding(profile, peer, LaunchKind::Ssh)?,
            created: Instant::now(),
        })
    }

    pub fn mesh_desktop_target(&self, profile: &str, peer: &str) -> Result<MeshLaunchTarget> {
        Ok(MeshLaunchTarget {
            binding: self.launch_binding(profile, peer, LaunchKind::Desktop)?,
            created: Instant::now(),
        })
    }

    fn check_mesh_target(
        &self,
        target: &MeshLaunchTarget,
        kind: LaunchKind,
        approved: Instant,
    ) -> Result<()> {
        let current = self.launch_binding(&target.binding.profile, &target.binding.peer, kind)?;
        target.check(&current, approved)
    }

    pub fn mesh_connect_ssh(
        &self,
        target: MeshLaunchTarget,
        user: String,
        port: u16,
        remember: bool,
    ) {
        let Some(_op) = self.inner.shell.ops().try_acquire_one(OpKind::MeshSsh) else {
            return;
        };
        let approved = Instant::now();
        let service = self.clone();
        self.spawn(async move {
            let _op = _op;
            let result = (|| {
                let user = terminal::validate_ssh_user(&user)?;
                service.check_mesh_target(&target, LaunchKind::Ssh, approved)?;
                if remember {
                    service.save_mesh_ssh_prefs(
                        &target.binding.profile,
                        &target.binding.peer,
                        user.as_deref().unwrap_or_default(),
                        port,
                    )?;
                    service.check_mesh_target(&target, LaunchKind::Ssh, approved)?;
                }
                terminal::launch_ssh_terminal(
                    target.destination(),
                    user.as_deref(),
                    port,
                    &service.inner.paths.runtime_dir,
                )
            })();
            match result {
                Ok(()) => service.toast(
                    ToastLevel::Info,
                    "已请求打开 SSH 终端。如提示验证，请在浏览器中完成",
                ),
                Err(err) => service.toast(ToastLevel::Error, err.to_string()),
            }
        });
    }

    pub fn refresh_tailremote(&self) {
        let Some(_op) = self.inner.shell.ops().try_acquire_one(OpKind::TailRemote) else {
            return;
        };
        let service = self.clone();
        self.spawn(async move {
            let _op = _op;
            let status = crate::tailremote::query_status(&service.inner.paths).await;
            service.inner.mesh.set_tailremote(status);
            service.publish_mesh_view();
        });
    }

    pub fn install_tailremote(&self) {
        let Some(_op) = self.inner.shell.ops().try_acquire_one(OpKind::TailRemote) else {
            return;
        };
        let service = self.clone();
        self.spawn(async move {
            let _op = _op;
            let handle = service.inner.shell.tasks().start(
                TaskKind::TailRemoteDownload,
                format!("下载 TailRemote ({})", crate::tailremote::VERSION),
                "准备下载并校验 SHA-256…",
                true,
            );
            let cancel = handle.token().clone();
            let result = crate::tailremote::install_with_progress(
                &service.inner.paths,
                &service.resource_network(),
                &cancel,
                |done, total, speed| {
                    handle.set_progress(done, total, speed);
                },
            )
            .await;
            match result {
                Ok(()) => {
                    let status = crate::tailremote::query_status(&service.inner.paths).await;
                    service.inner.mesh.set_tailremote(status);
                    service.publish_mesh_view();
                    handle.complete("TailRemote 安装完成", None);
                    service.notify(ToastLevel::Success, "TailRemote 组件已安装并校验");
                }
                Err(_) => {
                    if handle.is_cancelled() {
                        handle.mark_canceled("TailRemote 下载已取消");
                    } else {
                        let msg =
                            "TailRemote 安装或校验失败，请检查网络和安装目录后重试".to_owned();
                        handle.fail(msg.clone());
                        service.notify(ToastLevel::Error, msg);
                    }
                }
            }
        });
    }

    pub fn uninstall_tailremote(&self) {
        let Some(_op) = self.inner.shell.ops().try_acquire_one(OpKind::TailRemote) else {
            return;
        };
        let service = self.clone();
        self.spawn(async move {
            let _op = _op;
            let res = tokio::task::spawn_blocking({
                let paths = service.inner.paths.clone();
                move || crate::tailremote::uninstall(&paths)
            })
            .await
            .map_err(|_| Error::other("卸载 TailRemote 失败"))
            .and_then(|r| r);
            match res {
                Ok(()) => {
                    service.inner.mesh.set_tailremote(
                        crate::tailremote::query_status(&service.inner.paths).await,
                    );
                    service.publish_mesh_view();
                    service.toast(ToastLevel::Success, "已卸载托管的 TailRemote 组件");
                }
                Err(_) => service.toast(ToastLevel::Error, "无法卸载 TailRemote，请关闭组件后重试"),
            }
        });
    }

    pub fn start_tailremote(&self) {
        let Some(_op) = self.inner.shell.ops().try_acquire_one(OpKind::TailRemote) else {
            return;
        };
        let service = self.clone();
        self.spawn(async move {
            let _op = _op;
            match crate::tailremote::start_host(&service.inner.paths).await {
                Ok(status) => {
                    service.inner.mesh.set_tailremote(status);
                    service.publish_mesh_view();
                    service.toast(
                        ToastLevel::Info,
                        "已发送主机启动请求，请在 TailRemote 中检查运行状态",
                    );
                }
                Err(err) => service.toast(ToastLevel::Error, err.to_string()),
            }
        });
    }

    pub fn stop_tailremote(&self) {
        let Some(_op) = self.inner.shell.ops().try_acquire_one(OpKind::TailRemote) else {
            return;
        };
        let service = self.clone();
        self.spawn(async move {
            let _op = _op;
            match crate::tailremote::stop_host(&service.inner.paths).await {
                Ok(status) => {
                    service.inner.mesh.set_tailremote(status);
                    service.publish_mesh_view();
                    service.toast(
                        ToastLevel::Info,
                        "已发送主机停止请求，请在 TailRemote 中检查会话状态",
                    );
                }
                Err(err) => service.toast(ToastLevel::Error, err.to_string()),
            }
        });
    }

    pub fn open_tailremote_panel(&self) {
        let service = self.clone();
        self.spawn(async move {
            match tailremote::open_panel(&service.inner.paths) {
                Ok(()) => service.toast(
                    ToastLevel::Info,
                    "已请求打开面板，若未显示请直接打开 TailRemote 应用",
                ),
                Err(err) => service.toast(ToastLevel::Error, err.to_string()),
            }
        });
    }

    pub fn mesh_open_remote_desktop(&self, target: MeshLaunchTarget) {
        let Some(_op) = self.inner.shell.ops().try_acquire_one(OpKind::MeshDesktop) else {
            return;
        };
        let approved = Instant::now();
        let service = self.clone();
        self.spawn(async move {
            let _op = _op;
            match service.open_desktop(target, approved).await {
                Ok(()) => service.toast(
                    ToastLevel::Info,
                    "已请求打开浏览器，请在 TailRemote 中完成验证",
                ),
                Err(err) => service.toast(ToastLevel::Error, err.to_string()),
            }
        });
    }

    async fn open_desktop(&self, target: MeshLaunchTarget, approved: Instant) -> Result<()> {
        self.check_mesh_target(&target, LaunchKind::Desktop, approved)?;
        let binding = &target.binding;
        let url = if let Some(addr) = target.bridge() {
            let weak = std::sync::Arc::downgrade(&self.inner);
            let profile = binding.profile.clone();
            let peer = binding.peer.clone();
            let session = self
                .inner
                .mesh
                .controller()
                .discovery_sessions()
                .remove(&profile)
                .filter(|session| session.generation == binding.session.0)
                .ok_or_else(|| Error::other("组网连接已变化，请重新选择目标设备"))?;
            let valid = move || {
                weak.upgrade().is_some_and(|inner| {
                    inner
                        .mesh
                        .controller()
                        .snapshot()
                        .networks
                        .iter()
                        .any(|net| {
                            net.profile_id == profile
                                && net.phase == MeshPhase::Connected
                                && net.peers.iter().any(|p| {
                                    p.online
                                        && p.id == peer
                                        && p.addresses
                                            .iter()
                                            .any(|s| s.parse::<IpAddr>() == Ok(addr.ip()))
                                })
                        })
                })
            };
            let port = self
                .inner
                .mesh
                .tailremote_bridges()
                .ensure_bridge(session, &binding.peer, addr, &binding.destination, valid)
                .await?;
            format!("http://127.0.0.1:{port}")
        } else {
            binding.destination.clone()
        };
        self.check_mesh_target(&target, LaunchKind::Desktop, approved)?;
        if !crate::system::open_url(&url).await {
            return Err(Error::other("无法打开远程桌面，请检查默认浏览器设置"));
        }
        Ok(())
    }

    pub fn mesh_wake_peer(&self, profile_id: &str, peer_id: &str) {
        let mesh = self.inner.mesh.controller().snapshot();
        let trust = self.inner.mesh.trust().devices_for_mesh(&mesh);
        if let Err(err) = external_records(&trust, profile_id, peer_id, None) {
            self.toast(ToastLevel::Error, err.to_string());
            return;
        }
        let Some((provider, peer)) = mesh
            .networks
            .iter()
            .find(|n| n.profile_id == profile_id && n.phase == MeshPhase::Connected)
            .and_then(|n| {
                n.peers
                    .iter()
                    .find(|p| p.id == peer_id && !p.online)
                    .map(|p| (n.provider, p))
            })
        else {
            self.toast(ToastLevel::Error, "设备状态已变化，请刷新后重试");
            return;
        };
        if let Err(err) = external_records(
            &trust,
            profile_id,
            peer_id,
            Some((provider, &peer.addresses)),
        ) {
            self.toast(ToastLevel::Error, err.to_string());
            return;
        }
        let target = peer.name.clone();
        let service = self.clone();
        self.spawn(async move {
            match tailremote::wake_peer(&service.inner.paths, &target).await {
                Ok(()) => service.toast(ToastLevel::Info, "已发送唤醒请求"),
                Err(err) => service.toast(ToastLevel::Error, err.to_string()),
            }
        });
    }

    /// The dashboard needs only the presence of preferences. Fetch the
    /// editable values locally when the user opens the respective dialog.
    pub(super) fn peer_prefs_snapshot(&self) -> PeerPrefs {
        self.inner.mesh.with_peer_prefs_read(|map| {
            map.keys()
                .map(|key| (key.clone(), MeshPeerPrefs::default()))
                .collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    #[test]
    fn migrates_only_safe_origins_and_keeps_ssh_prefill_separate() {
        let dir = tempfile::tempdir().unwrap();
        let paths = crate::paths::AppPaths::from_root(dir.path());
        paths.ensure().unwrap();
        let store = crate::storage::Store::open(&paths).unwrap();
        let mut prefs = PeerPrefs::new();
        for (key, value) in [
            ("net:one", "http://demo.example:7444/?token=fixture-marker"),
            ("net:two", "https://demo.example:7443/"),
            ("net:three", "https://user:fixture-marker@demo.example"),
        ] {
            prefs.insert(
                key.to_owned(),
                MeshPeerPrefs {
                    ssh_user: if key == "net:one" {
                        "demo".into()
                    } else {
                        String::new()
                    },
                    ssh_port: 22,
                    tailremote_url: value.into(),
                },
            );
        }
        store.save_mesh_peer_prefs(&prefs).unwrap();
        let clean = load_peer_prefs(&store);
        assert_eq!(clean["net:one"].ssh_user, "demo");
        assert!(clean["net:one"].tailremote_url.is_empty());
        assert_eq!(clean["net:two"].tailremote_url, "https://demo.example:7443");
        assert!(!clean.contains_key("net:three"));
        assert!(
            !serde_json::to_string(&store.mesh_peer_prefs().unwrap())
                .unwrap()
                .contains("fixture-marker")
        );
        assert_eq!(load_peer_prefs(&store), clean);
    }

    fn demo_mesh() -> MeshSnapshot {
        let profile = crate::mesh::MeshProfile {
            id: "fixture-network".into(),
            hostname: "fixture-host".into(),
            ..Default::default()
        };
        let peer = MeshPeer {
            id: "peer".into(),
            name: "demo".into(),
            online: true,
            addresses: vec!["192.0.2.20".into()],
            xrose: Some(crate::mesh::sync::Hello {
                tailremote_direct: true,
                tailremote_port: Some(8444),
                ..Default::default()
            }),
            ..Default::default()
        };
        MeshSnapshot {
            profiles: vec![profile.summary()],
            networks: vec![MeshRuntimeView {
                profile_id: profile.id,
                phase: MeshPhase::Connected,
                peers: vec![peer],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn review_expires_and_binds_action_session_peer_site_and_method() {
        let mut mesh = demo_mesh();
        let bind = |mesh: &MeshSnapshot, generation, kind, custom: &str| {
            resolve_binding(
                mesh,
                &TrustView::default(),
                "fixture-network",
                "peer",
                (generation, None),
                kind,
                &MeshPeerPrefs {
                    tailremote_url: custom.into(),
                    ..Default::default()
                },
            )
        };
        let opened = Instant::now();
        let mut target = MeshLaunchTarget {
            binding: bind(&mesh, 1, LaunchKind::Desktop, "").unwrap(),
            created: opened,
        };
        let desktop = |mesh: &MeshSnapshot| bind(mesh, 1, LaunchKind::Desktop, "").unwrap();
        assert_eq!(target.destination(), "http://192.0.2.20:8444");
        assert_eq!(target.bridge().unwrap().port(), 8444);
        assert!(target.check(&desktop(&mesh), opened).is_ok());
        let mut changed_record = desktop(&mesh);
        changed_record.records.push(("record".into(), true));
        assert!(target.check(&changed_record, opened).is_err());
        let unavailable = TrustView {
            error: Some("fixture".into()),
            ..Default::default()
        };
        assert!(external_records(&unavailable, "fixture-network", "peer", None).is_err());
        assert!(
            target
                .check(&bind(&mesh, 2, LaunchKind::Desktop, "").unwrap(), opened)
                .is_err()
        );
        assert!(
            target
                .check(&bind(&mesh, 1, LaunchKind::Ssh, "").unwrap(), opened)
                .is_err()
        );
        assert!(
            target
                .check(
                    &bind(&mesh, 1, LaunchKind::Desktop, "https://192.0.2.20:8444").unwrap(),
                    opened
                )
                .is_err()
        );
        assert!(
            bind(
                &mesh,
                1,
                LaunchKind::Desktop,
                "http://elsewhere.example:8444"
            )
            .is_err()
        );
        assert!(bind(&mesh, 1, LaunchKind::Desktop, "http://127.0.0.1:8444").is_err());
        assert!(
            target
                .check(&desktop(&mesh), opened + Duration::from_secs(120))
                .is_err()
        );
        target.created = Instant::now();
        mesh.networks[0].peers[0]
            .xrose
            .as_mut()
            .unwrap()
            .tailremote_port = Some(9444);
        assert!(target.check(&desktop(&mesh), Instant::now()).is_err());
        let ssh = MeshLaunchTarget {
            binding: bind(&mesh, 1, LaunchKind::Ssh, "").unwrap(),
            created: Instant::now(),
        };
        mesh.networks[0].peers[0].addresses = vec!["192.0.2.21".into()];
        assert!(
            ssh.check(
                &bind(&mesh, 1, LaunchKind::Ssh, "").unwrap(),
                Instant::now()
            )
            .is_err()
        );
        mesh.networks[0].peers[0].online = false;
        assert!(bind(&mesh, 1, LaunchKind::Ssh, "").is_err());
    }

    #[tokio::test]
    async fn tailremote_bridge_rewrites_origin_isolates_cookies_and_reuses_port() {
        async fn spawn_echo_peer(cookie_val: &'static str) -> (SocketAddr, AbortOnDropHandle<()>) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let task = tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else {
                        break;
                    };
                    let mut reader = BufReader::new(&mut sock);
                    let mut head = String::new();
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).await.unwrap() == 0 {
                            break;
                        }
                        head.push_str(&line);
                        if line == "\r\n" {
                            break;
                        }
                    }
                    assert!(head.contains(&format!("Host: {addr}\r\n")));
                    assert!(head.contains(&format!("Origin: http://{addr}\r\n")));
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nSet-Cookie: tr_auth={cookie_val}; HttpOnly; SameSite=Strict\r\nContent-Length: {}\r\n\r\n{cookie_val}",
                        cookie_val.len()
                    );
                    reader.get_mut().write_all(resp.as_bytes()).await.unwrap();
                }
            });
            (addr, AbortOnDropHandle::new(task))
        }

        let (peer1, _g1) = spawn_echo_peer("tok1").await;
        let (peer2, _g2) = spawn_echo_peer("tok2").await;
        let manager = TailRemoteBridgeManager::default();

        let session = |generation| DiscoverySession {
            profile: "prof".into(),
            generation,
            stopped: Default::default(),
        };
        let p1_a = manager
            .ensure_bridge(session(1), "peer-1", peer1, "site", || true)
            .await
            .unwrap();
        let p1_b = manager
            .ensure_bridge(session(1), "peer-1", peer1, "site", || true)
            .await
            .unwrap();
        assert_eq!(p1_a, p1_b);
        let p2 = manager
            .ensure_bridge(session(1), "peer-2", peer2, "site", || true)
            .await
            .unwrap();
        assert_ne!(p1_a, p2);

        let mut c1 = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, p1_a))
            .await
            .unwrap();
        c1.write_all(
            format!(
                "POST /api/offer HTTP/1.1\r\nHost: 127.0.0.1:{p1_a}\r\nOrigin: http://127.0.0.1:{p1_a}\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        let mut resp1 = String::new();
        c1.read_to_string(&mut resp1).await.unwrap();
        assert!(resp1.contains("Set-Cookie: xrf_"));
        assert!(resp1.contains("tok1"));

        let mut c2 = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, p2))
            .await
            .unwrap();
        c2.write_all(
            format!(
                "POST /api/offer HTTP/1.1\r\nHost: 127.0.0.1:{p2}\r\nOrigin: http://127.0.0.1:{p2}\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        let mut resp2 = String::new();
        c2.read_to_string(&mut resp2).await.unwrap();
        let sc1 = resp1
            .lines()
            .find(|l| l.starts_with("Set-Cookie:"))
            .unwrap();
        let sc2 = resp2
            .lines()
            .find(|l| l.starts_with("Set-Cookie:"))
            .unwrap();
        let name1 = sc1.split('=').next().unwrap();
        let name2 = sc2.split('=').next().unwrap();
        assert_ne!(name1, name2);

        assert!(
            TcpListener::bind((Ipv4Addr::LOCALHOST, p1_a))
                .await
                .is_err(),
            "bridge listener should still own p1_a before clear_all"
        );
        let next = session(2);
        let changed = manager
            .ensure_bridge(next.clone(), "peer-1", peer1, "site", || true)
            .await
            .unwrap();
        assert_ne!(p1_a, changed);
        next.stopped.cancel();
        assert!(
            manager
                .ensure_bridge(next, "peer-1", peer1, "site", || true)
                .await
                .is_err()
        );
        manager.clear_all();
        let rebound = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                match TcpListener::bind((Ipv4Addr::LOCALHOST, p1_a)).await {
                    Ok(listener) => break listener,
                    Err(_) => tokio::time::sleep(std::time::Duration::from_millis(10)).await,
                }
            }
        })
        .await
        .expect("bridge listener remained open after clear_all");
        drop(rebound);
    }
}
