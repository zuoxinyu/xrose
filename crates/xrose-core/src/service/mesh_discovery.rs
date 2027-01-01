//! Keep discovery sockets scoped to currently connected overlays and bound their concurrency.
use super::{AppService, Inner, ToastLevel};
use crate::{
    Error, Result,
    mesh::{
        MeshPhase, MeshProvider, MeshRuntimeView, MeshSnapshot,
        controller::DiscoverySession,
        sync::{self, Hello},
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpSocket, TcpStream},
    task::{JoinHandle, JoinSet},
    time::{Instant, timeout, timeout_at},
};

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Target {
    pub profile: String,
    pub peer: String,
    generation: u64,
    ip: IpAddr,
    source: IpAddr,
}
impl Target {
    pub async fn connect(&self) -> Result<TcpStream> {
        let socket = if self.ip.is_ipv4() {
            TcpSocket::new_v4()?
        } else {
            TcpSocket::new_v6()?
        };
        socket.bind(SocketAddr::new(self.source, 0))?;
        socket
            .connect(SocketAddr::new(self.ip, sync::PORT))
            .await
            .map_err(|_| Error::other("无法连接对端 Xrose，请检查组网连接及 TCP 46973 访问权限"))
    }
}
type Sessions = BTreeMap<String, DiscoverySession>;
type Bind = (IpAddr, Option<u64>);
const RELAY: Bind = (IpAddr::V4(Ipv4Addr::LOCALHOST), None);

fn usable(ip: IpAddr) -> bool {
    if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() {
        return false;
    }
    match ip {
        IpAddr::V4(a) => !a.is_broadcast() && !a.is_link_local() && a.octets()[0] != 0,
        // No zone IDs are supplied by the mesh backend. Never dial a link-local or mapped address.
        IpAddr::V6(a) => !a.is_unicast_link_local() && a.to_ipv4().is_none(),
    }
}

fn ips(addrs: &[String]) -> impl Iterator<Item = IpAddr> + '_ {
    addrs
        .iter()
        .filter_map(|addr| addr.parse().ok())
        .filter(|a| usable(*a))
}

fn live(mesh: &MeshSnapshot) -> impl Iterator<Item = &MeshRuntimeView> {
    mesh.networks
        .iter()
        .filter(|n| n.phase == MeshPhase::Connected && !n.user_stopped && n.error.is_none())
}

/// Ignore a reused or ambiguous local address even if just one of its peers matches.
fn owner(mesh: &MeshSnapshot, ip: IpAddr) -> Option<&MeshRuntimeView> {
    let mut owners = live(mesh).filter(|n| ips(&n.addresses).any(|a| a == ip));
    let net = owners.next()?;
    (owners.next().is_none() && net.provider == MeshProvider::EasyTier).then_some(net)
}

fn easy_addresses<'a>(
    mesh: &'a MeshSnapshot,
    n: &'a MeshRuntimeView,
) -> impl Iterator<Item = IpAddr> + 'a {
    ips(&n.addresses).filter(move |ip| owner(mesh, *ip).is_some_and(|net| std::ptr::eq(net, n)))
}

fn binds(mesh: &MeshSnapshot, sessions: &Sessions) -> BTreeSet<Bind> {
    let mut wanted = BTreeSet::from([RELAY]);
    for n in live(mesh).filter(|n| n.provider == MeshProvider::EasyTier) {
        if let Some(session) = sessions.get(&n.profile_id) {
            wanted.extend(easy_addresses(mesh, n).map(|a| (a, Some(session.generation))));
        }
    }
    wanted
}

/// More than one online peer claiming an address is not a usable destination.
fn peer_ips(n: &MeshRuntimeView) -> BTreeMap<IpAddr, Option<&str>> {
    let mut result = BTreeMap::new();
    for peer in n.peers.iter().filter(|p| p.online && !p.id.is_empty()) {
        for ip in ips(&peer.addresses) {
            let entry = result.entry(ip).or_insert(Some(peer.id.as_str()));
            if *entry != Some(peer.id.as_str()) {
                *entry = None;
            }
        }
    }
    result
}

fn targets(mesh: &MeshSnapshot, sessions: &Sessions) -> BTreeSet<Target> {
    let mut result = BTreeSet::new();
    for n in live(mesh) {
        let Some(session) = sessions.get(&n.profile_id) else {
            continue;
        };
        let local: Vec<_> = easy_addresses(mesh, n).collect();
        for (ip, peer) in peer_ips(n) {
            let Some(peer) = peer else { continue };
            if ips(&n.addresses).any(|a| a == ip) {
                continue;
            }
            let source = match n.provider {
                MeshProvider::EasyTier => {
                    local.iter().copied().find(|a| a.is_ipv4() == ip.is_ipv4())
                }
                MeshProvider::Tailscale => {
                    let (net, tun) = if ip.is_ipv4() {
                        ("100.64.0.0/10", crate::mesh::TAILSCALE_TUN_ADDRESS)
                    } else {
                        (
                            "fd7a:115c:a1e0::/48",
                            crate::mesh::TAILSCALE_TUN_IPV6_ADDRESS,
                        )
                    };
                    net.parse::<ipnet::IpNet>()
                        .unwrap()
                        .contains(&ip)
                        .then(|| tun.parse::<ipnet::IpNet>().unwrap().addr())
                }
            };
            if let Some(source) = source {
                result.insert(Target {
                    profile: n.profile_id.clone(),
                    peer: peer.into(),
                    generation: session.generation,
                    ip,
                    source,
                });
            }
        }
    }
    result
}

fn network_for(mesh: &MeshSnapshot, listener: IpAddr, remote: IpAddr) -> Option<&MeshRuntimeView> {
    if !usable(listener) || !usable(remote) || listener.is_ipv4() != remote.is_ipv4() {
        return None;
    }
    let n = owner(mesh, listener)?;
    if ips(&n.addresses).any(|ip| ip == remote) {
        return None;
    }
    peer_ips(n).get(&remote).copied().flatten()?;
    Some(n)
}

/// TailRemote direct mode is reachable over Tailscale only through inbound access or an explicit forward.
fn tailremote_reachable(profile: &crate::mesh::MeshProfileView, port: u16) -> bool {
    profile.provider != MeshProvider::Tailscale
        || profile.tailscale.allow_inbound
        || profile
            .service_forwards
            .iter()
            .any(|r| r.protocol == crate::mesh::ForwardProtocol::Tcp && r.port == port)
}

fn current(
    inner: &Inner,
    session: &DiscoverySession,
    local: Bind,
    remote: IpAddr,
) -> Option<crate::mesh::MeshProfileView> {
    let mesh = inner.mesh.controller().snapshot();
    let net = match local.1 {
        Some(generation) if generation == session.generation => {
            network_for(&mesh, local.0, remote)?
        }
        None if local == RELAY => live(&mesh)
            .find(|n| n.provider == MeshProvider::Tailscale && n.profile_id == session.profile)?,
        _ => return None,
    };
    if net.profile_id != session.profile || session.stopped.is_cancelled() {
        return None;
    }
    let provider = net.provider;
    mesh.profiles
        .into_iter()
        .find(|p| p.id == session.profile && p.provider == provider)
}

fn hello(inner: &Inner, p: &crate::mesh::MeshProfileView) -> Hello {
    let mut hello = Hello::local(p.advertised_subnets.clone());
    inner.mesh.with_tailremote_read(|tr| {
        if tr.running && (tr.url.is_some() || tr.direct_enabled) {
            let port = tr.port.unwrap_or(if tr.direct_enabled {
                crate::tailremote::DEFAULT_DIRECT_PORT
            } else {
                crate::tailremote::DEFAULT_PORT
            });
            let direct = tr.url.is_none() && tr.direct_enabled;
            if !direct || tailremote_reachable(p, port) {
                hello.tailremote_port = Some(port);
                hello.tailremote_direct = direct;
            }
        }
    });
    hello
}

async fn incoming(
    inner: Arc<Inner>,
    local: Bind,
    mut s: TcpStream,
    remote: IpAddr,
    permit: tokio::sync::OwnedSemaphorePermit,
) {
    let deadline = Instant::now() + Duration::from_secs(15);
    let session = if local == RELAY {
        if remote != Ipv4Addr::LOCALHOST {
            return;
        }
        let auth = sync::accept_relay(&mut s, |user, password| {
            inner.mesh.controller().relay_session(user, password)
        });
        let Ok(Ok(session)) = timeout_at(deadline, auth).await else {
            return;
        };
        session
    } else {
        let mesh = inner.mesh.controller().snapshot();
        let Some(n) = network_for(&mesh, local.0, remote) else {
            return;
        };
        let Some(session) = inner
            .mesh
            .controller()
            .discovery_sessions()
            .remove(&n.profile_id)
        else {
            return;
        };
        if local.1 != Some(session.generation) {
            return;
        }
        session
    };
    let stopped = session.stopped.clone();
    let serve = async move {
        let Ok(Ok(command)) = timeout_at(deadline, sync::read_command(&mut s)).await else {
            return;
        };
        let Some(profile) = current(&inner, &session, local, remote) else {
            return;
        };
        if let sync::Command::Trust { pairing } = command {
            if inner
                .mesh
                .controller()
                .trust_session(&session.profile)
                .map(|(g, _)| g)
                != Some(session.generation)
            {
                return;
            }
            // The trust handler owns its handshake timeout and transfers the permit before waiting.
            AppService { inner }
                .accept_mesh_trust(session.profile, session.generation, s, pairing, permit)
                .await;
            return;
        }
        let hello = hello(&inner, &profile);
        let offer = || {
            current(&inner, &session, local, remote)?;
            inner
                .mesh
                .sync()
                .offer
                .lock()
                .as_ref()
                .filter(|o| {
                    o.profile == session.profile
                        && o.generation == session.generation
                        && o.mode == sync::ShareMode::SharingCode
                })
                .cloned()
        };
        let _ = timeout_at(deadline, sync::serve_legacy(s, command, hello, offer)).await;
    };
    tokio::select! {
        biased;
        _ = stopped.cancelled() => {}
        _ = serve => {}
    }
}

fn listen(listener: TcpListener, local: Bind, weak: Weak<Inner>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let permits = Arc::new(tokio::sync::Semaphore::new(12));
        while let Ok((s, remote)) = listener.accept().await {
            let Some(inner) = weak.upgrade() else { break };
            let Ok(permit) = permits.clone().try_acquire_owned() else {
                continue;
            };
            tokio::spawn(incoming(inner, local, s, remote.ip(), permit));
        }
    })
}

impl AppService {
    pub(super) fn sync_target(&self, profile: &str, peer: &str) -> Result<Target> {
        let sessions = self.inner.mesh.controller().discovery_sessions();
        let wanted = targets(&self.inner.mesh.controller().snapshot(), &sessions);
        let known = self.inner.mesh.sync().discovered.read();
        wanted
            .into_iter()
            .find(|t| t.profile == profile && t.peer == peer && known.contains_key(t))
            .ok_or_else(|| Error::other("设备已离线或尚未发现 Xrose，请重新选择"))
    }
    pub(super) fn annotate_peers(&self, mesh: &mut MeshSnapshot) {
        let sessions = self.inner.mesh.controller().discovery_sessions();
        let known = self.inner.mesh.sync().discovered.read();
        let mut found = BTreeMap::new();
        if !known.is_empty() {
            for target in targets(mesh, &sessions) {
                if let Some(hello) = known.get(&target) {
                    found.entry((target.profile, target.peer)).or_insert(hello);
                }
            }
        }
        for n in &mut mesh.networks {
            for p in &mut n.peers {
                p.xrose = if p.online {
                    found.remove(&(n.profile_id.clone(), p.id.clone())).cloned()
                } else {
                    None
                };
            }
        }
    }
    pub(super) fn start_mesh_discovery(&self) {
        let weak = Arc::downgrade(&self.inner);
        // A startup connection can request a worker as soon as AppService is returned.
        let relay = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .ok()
            .and_then(|listener| {
                listener.set_nonblocking(true).ok()?;
                self.inner.mesh.controller().sync_port.store(
                    listener.local_addr().ok()?.port(),
                    std::sync::atomic::Ordering::Release,
                );
                Some(listener)
            });
        self.spawn(async move {
            let mut listeners = BTreeMap::<Bind, JoinHandle<()>>::new();
            if let Some(relay) = relay.and_then(|s| TcpListener::from_std(s).ok()) {
                listeners.insert(RELAY, listen(relay, RELAY, weak.clone()));
            }
            let mut retry = BTreeMap::<Target, Instant>::new();
            let mut probes = JoinSet::new();
            let mut failed = BTreeSet::new();
            loop {
                let Some(inner) = weak.upgrade() else { break };
                let sessions = inner.mesh.controller().discovery_sessions();
                let mesh = inner.mesh.controller().snapshot();
                let wanted = targets(&mesh, &sessions);
                let binds = binds(&mesh, &sessions);
                // Drain a retired listener before binding the same address for its successor.
                let retired: Vec<_> = listeners
                    .iter()
                    .filter_map(|(key, task)| {
                        (!binds.contains(key) || task.is_finished()).then_some(*key)
                    })
                    .collect();
                for key in retired {
                    if let Some(task) = listeners.remove(&key) {
                        task.abort();
                        let _ = task.await;
                    }
                }
                failed.retain(|ip| binds.contains(ip));
                for local @ (ip, _) in binds {
                    if listeners.contains_key(&local) {
                        continue;
                    }
                    let port = if ip.is_loopback() { 0 } else { sync::PORT };
                    match TcpListener::bind(SocketAddr::new(ip, port)).await {
                        Ok(listener) => {
                            if ip.is_loopback()
                                && let Ok(addr) = listener.local_addr()
                            {
                                inner
                                    .mesh
                                    .controller()
                                    .sync_port
                                    .store(addr.port(), std::sync::atomic::Ordering::Release);
                            }
                            failed.remove(&local);
                            listeners.insert(local, listen(listener, local, weak.clone()));
                        }
                        Err(_) if failed.insert(local) => AppService {
                            inner: inner.clone(),
                        }
                        .notify(ToastLevel::Warning, "无法监听组网发现端口，请检查端口占用"),
                        Err(_) => {}
                    }
                }
                while let Some(Ok((key, answer))) = probes.try_join_next() {
                    if wanted.contains(&key) {
                        let mut cache = inner.mesh.sync().discovered.write();
                        if let Some(hello) = answer {
                            cache.insert(key, hello);
                        } else {
                            cache.remove(&key);
                        }
                    }
                }
                inner
                    .mesh
                    .sync()
                    .discovered
                    .write()
                    .retain(|k, _| wanted.contains(k));
                retry.retain(|k, _| wanted.contains(k));
                inner.mesh.sync().expire_shares(&sessions);
                let now = Instant::now();
                let mut due: Vec<_> = wanted
                    .into_iter()
                    .filter(|k| retry.get(k).is_none_or(|t| *t <= now))
                    .collect();
                due.sort_by_key(|k| retry.get(k).copied());
                for key in due.into_iter().take(8usize.saturating_sub(probes.len())) {
                    retry.insert(key.clone(), now + Duration::from_secs(30));
                    let stopped = sessions[&key.profile].stopped.clone();
                    probes.spawn(async move {
                        let result = tokio::select! {
                            biased;
                            _ = stopped.cancelled() => None,
                            answer = timeout(Duration::from_secs(3), async {
                                sync::discover(key.connect().await?).await
                            }) => answer.ok().and_then(Result::ok),
                        };
                        (key, result)
                    });
                }
                drop(inner);
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            for task in listeners.into_values() {
                task.abort();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DiscoverySession, RELAY, Sessions, binds, network_for, tailremote_reachable, targets,
    };
    use crate::mesh::{
        ForwardProtocol, MeshPeer, MeshPhase, MeshProfile, MeshProvider, MeshRuntimeView,
        MeshSnapshot, ServiceForward,
    };
    fn sessions(mesh: &MeshSnapshot, generation: u64) -> Sessions {
        mesh.networks
            .iter()
            .map(|n| {
                (
                    n.profile_id.clone(),
                    DiscoverySession {
                        profile: n.profile_id.clone(),
                        generation,
                        stopped: Default::default(),
                    },
                )
            })
            .collect()
    }

    #[test]
    fn easytier_ipv6_dual_stack_and_reuse_are_bound_to_the_address_owner_and_generation() {
        let mut mesh = MeshSnapshot {
            networks: vec![MeshRuntimeView {
                profile_id: "overlay-a".into(),
                provider: MeshProvider::EasyTier,
                phase: MeshPhase::Connected,
                addresses: ["::", "::1", "fe80::1", "::ffff:192.0.2.1", "2001:db8::1"]
                    .map(String::from)
                    .into(),
                peers: vec![MeshPeer {
                    id: "remote".into(),
                    online: true,
                    addresses: ["192.0.2.2", "2001:db8::2", "2001:db8::2", "ff02::1", "::1"]
                        .map(String::from)
                        .into(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let v6 = "2001:db8::1".parse().unwrap();
        let remote = "2001:db8::2".parse().unwrap();
        let initial = sessions(&mesh, 1);
        assert_eq!(binds(&mesh, &initial), [RELAY, (v6, Some(1))].into());
        let ipv6 = targets(&mesh, &initial);
        assert_eq!(ipv6.len(), 1);
        assert!(ipv6.iter().all(|t| t.source == v6 && t.ip == remote));
        assert!(network_for(&mesh, v6, remote).is_some());
        mesh.networks[0].addresses.push("192.0.2.1".into());
        let dual = targets(&mesh, &initial);
        assert_eq!(dual.len(), 2);
        assert!(dual.iter().all(|t| t.ip.is_ipv4() == t.source.is_ipv4()));
        assert!(dual.is_disjoint(&targets(&mesh, &sessions(&mesh, 2))));
        let mut other = mesh.networks[0].clone();
        other.profile_id = "overlay-b".into();
        mesh.networks.push(other);
        assert!(network_for(&mesh, v6, remote).is_none());
        assert!(targets(&mesh, &sessions(&mesh, 3)).is_empty());
        assert_eq!(binds(&mesh, &sessions(&mesh, 3)), [RELAY].into());
        mesh.networks.remove(0);
        assert!(dual.is_disjoint(&targets(&mesh, &sessions(&mesh, 3))));
        let mut ambiguous = mesh.networks[0].peers[0].clone();
        ambiguous.id = "another".into();
        mesh.networks[0].peers.push(ambiguous);
        assert!(network_for(&mesh, v6, remote).is_none());
        assert!(targets(&mesh, &sessions(&mesh, 3)).is_empty());
    }

    #[test]
    fn peer_discovery_requires_a_live_overlay_and_uses_its_local_source() {
        let easy = MeshRuntimeView {
            provider: MeshProvider::EasyTier,
            profile_id: "east".into(),
            phase: MeshPhase::Connected,
            addresses: vec!["192.0.2.1".into()],
            peers: vec![MeshPeer {
                id: "one".into(),
                online: true,
                addresses: vec!["192.0.2.2".into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        let ts = MeshRuntimeView {
            provider: MeshProvider::Tailscale,
            profile_id: "west".into(),
            phase: MeshPhase::Connected,
            peers: vec![MeshPeer {
                id: "two".into(),
                online: true,
                addresses: vec!["203.0.113.1".into(), "100.64.0.2".into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut mesh = MeshSnapshot {
            networks: vec![easy, ts],
            ..Default::default()
        };
        let sessions = sessions(&mesh, 1);
        let found = targets(&mesh, &sessions);
        assert_eq!(found.len(), 2);
        assert!(
            found
                .iter()
                .any(|t| t.ip.to_string() == "192.0.2.2" && t.source.to_string() == "192.0.2.1")
        );
        assert!(found.iter().any(|t| t.ip.to_string()=="100.64.0.2" && t.source.to_string()=="10.255.253.1"));
        let address = |s: &str| s.parse().unwrap();
        assert!(network_for(&mesh, address("192.0.2.1"), address("192.0.2.3")).is_none());
        assert!(network_for(&mesh, address("192.0.2.1"), address("192.0.2.2")).is_some());
        assert!(network_for(&mesh, address("127.0.0.1"), address("203.0.113.1")).is_none());
        mesh.networks[0].peers[0].online = false;
        mesh.networks[1].phase = MeshPhase::Disconnected;
        assert!(targets(&mesh, &sessions).is_empty());
        assert!(network_for(&mesh, address("127.0.0.1"), address("127.0.0.1")).is_none());
    }

    #[test]
    fn tailremote_reachability_follows_tailscale_inbound_policy() {
        let easy = MeshProfile {
            provider: MeshProvider::EasyTier,
            ..Default::default()
        }
        .summary();
        assert!(tailremote_reachable(&easy, 7444));

        let mut ts = MeshProfile {
            provider: MeshProvider::Tailscale,
            ..Default::default()
        };
        assert!(!tailremote_reachable(&ts.summary(), 7444));

        ts.service_forwards.push(ServiceForward {
            protocol: ForwardProtocol::Udp,
            port: 7444,
            target: "127.0.0.1:7444".parse().unwrap(),
            http: None,
        });
        assert!(!tailremote_reachable(&ts.summary(), 7444));

        ts.service_forwards.push(ServiceForward {
            protocol: ForwardProtocol::Tcp,
            port: 7444,
            target: "127.0.0.1:7444".parse().unwrap(),
            http: None,
        });
        assert!(tailremote_reachable(&ts.summary(), 7444));

        ts.service_forwards.clear();
        ts.tailscale.allow_inbound = true;
        assert!(tailremote_reachable(&ts.summary(), 7444));
    }
}
