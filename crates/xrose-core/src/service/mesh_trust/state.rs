//! Encrypted identities and grants; no network input is persisted before local approval.
use super::*;
use crate::{
    mcp::owner::DirectoryWriteLock,
    mesh::{MeshPeer, MeshPhase, MeshProfile, MeshRuntimeView, MeshSnapshot},
    paths::AppPaths,
    storage::Store,
};
use sha2::{Digest, Sha256};

pub(super) fn unavailable() -> Error {
    Error::other("设备信任库不可用，请检查存储或重置设备信任")
}
pub(super) fn denied() -> Error {
    Error::other("请求未获授权或已失效，请重新核对设备")
}

pub(super) fn fingerprint(value: &impl Serialize) -> Result<[u8; 32]> {
    let mut json = serde_json::to_value(value).map_err(|_| denied())?;
    json.sort_all_objects();
    Ok(Sha256::digest(serde_json::to_vec(&json).map_err(|_| denied())?).into())
}

// Never compare display names or addresses to decide whether two identities match.
fn profile_stamp(profile: &MeshProfile) -> Result<[u8; 32]> {
    match profile.provider {
        MeshProvider::EasyTier => fingerprint(&(
            profile.provider,
            &profile.network_name,
            &profile.network_secret.0,
            &profile.easytier.secure_mode.private_key.0,
            profile.easytier.config_server.enabled,
            profile
                .easytier
                .config_server
                .enabled
                .then(|| profile.easytier.config_server.effective_server_url()),
            profile
                .easytier
                .config_server
                .enabled
                .then_some(&profile.easytier.config_server.username.0),
            profile
                .easytier
                .config_server
                .enabled
                .then_some(&profile.easytier.config_server.machine_id),
        )),
        MeshProvider::Tailscale => fingerprint(&(
            profile.provider,
            &profile.control_url,
            &profile.tailscale.auth_key.0,
        )),
    }
}

#[derive(Clone)]
pub(super) struct Session {
    pub profile: String,
    pub generation: u64,
    pub locator: Vec<String>,
    profile_stamp: [u8; 32],
    runtime_stamp: [u8; 32],
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Publication {
    pub source: String,
    pub keys: BTreeSet<String>,
    pub digest: [u8; 32],
    pub label: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct FileGrant {
    count: usize,
    bytes: u64,
    dir: std::path::PathBuf,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Device {
    pub key: [u8; 32],
    pub pairing_id: String,
    pub peer: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locator: Vec<String>,
    pub name: String,
    pub confirmed: bool,
    pub blocked: bool,
    pub deny_config: bool,
    pub file_grant: Option<FileGrant>,
    #[serde(skip)]
    pub cancel: tokio_util::sync::CancellationToken,
    pub grants: BTreeMap<String, Publication>,
}

pub(in crate::service) fn device_matches_mesh_peer(
    provider: MeshProvider,
    device_peer: &str,
    device_locator: &[String],
    peer: &MeshPeer,
) -> bool {
    (!device_peer.is_empty() && !peer.id.is_empty() && device_peer == peer.id)
        || (provider == MeshProvider::EasyTier
            && !device_locator.is_empty()
            && peer.addresses.iter().any(|a| device_locator.contains(a)))
}

fn resolved_device_peer(
    net: Option<&MeshRuntimeView>,
    network_devices: &BTreeMap<String, Device>,
    device_id: &str,
    device: &Device,
) -> String {
    let Some(net) = net.filter(|n| n.provider == MeshProvider::EasyTier) else {
        return device.peer.clone();
    };
    if !device.peer.is_empty() && net.peers.iter().any(|p| p.id == device.peer) {
        return device.peer.clone();
    }
    if device.locator.is_empty() {
        return device.peer.clone();
    }
    let mut matched = net
        .peers
        .iter()
        .filter(|p| !p.id.is_empty() && p.addresses.iter().any(|a| device.locator.contains(a)));
    let Some(candidate) = matched.next() else {
        return device.peer.clone();
    };
    if matched.next().is_some() {
        return device.peer.clone();
    }
    if !device.blocked
        && network_devices.iter().any(|(other_id, other)| {
            other_id != device_id
                && (other.confirmed || other.blocked)
                && device_matches_mesh_peer(
                    MeshProvider::EasyTier,
                    &other.peer,
                    &other.locator,
                    candidate,
                )
        })
    {
        return device.peer.clone();
    }
    candidate.id.clone()
}

#[derive(Clone)]
pub(super) struct Contact {
    pub profile: String,
    pub epoch: String,
    pub id: String,
    pub device: Device,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Network {
    pub epoch: String,
    pub secret: [u8; 32],
    profile_stamp: [u8; 32],
    runtime_stamp: [u8; 32],
    pub devices: BTreeMap<String, Device>,
}
impl Network {
    fn matches(&self, s: &Session) -> bool {
        self.profile_stamp == s.profile_stamp && self.runtime_stamp == s.runtime_stamp
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Records {
    networks: BTreeMap<String, Network>,
}

#[derive(Default)]
struct Vault {
    revision: u64,
    records: Records,
    locked: bool,
}

#[derive(Default)]
pub(in crate::service) struct State {
    vault: RwLock<Vault>,
    pub(super) audit: audit::Audit,
    pub(super) queue: Mutex<Queue>,
    pub(super) delivery_guard: RwLock<()>,
}

impl State {
    pub(in crate::service) fn load(store: &Store, paths: &AppPaths) -> Self {
        let data = store
            .load_mesh_trust(paths)
            .and_then(|entry| {
                let Some((revision, raw)) = entry else {
                    return Ok(Vault::default());
                };
                let records: Records = serde_json::from_slice(&raw).map_err(|_| unavailable())?;
                Ok(Vault {
                    revision,
                    records,
                    locked: false,
                })
            })
            .unwrap_or_else(|_| Vault {
                locked: true,
                ..Default::default()
            });
        Self {
            vault: RwLock::new(data),
            ..Self::default()
        }
    }

    pub(in crate::service) fn close(&self) {
        for n in self.vault.read().records.networks.values() {
            for d in n.devices.values() {
                d.cancel.cancel();
            }
        }
        *self.queue.lock() = Queue::default();
    }

    pub(in crate::service) fn devices(&self) -> TrustView {
        self.devices_for_mesh(&MeshSnapshot::default())
    }

    pub(in crate::service) fn devices_for_mesh(&self, mesh: &MeshSnapshot) -> TrustView {
        let vault = self.vault.read();
        let mut view = TrustView::default();
        if vault.locked {
            view.error = Some(unavailable().to_string());
            return view;
        }
        for (profile, net) in &vault.records.networks {
            let runtime = mesh.networks.iter().find(|n| &n.profile_id == profile);
            for (id, d) in &net.devices {
                view.devices.push(DeviceView {
                    id: id.clone(),
                    profile: profile.clone(),
                    peer: resolved_device_peer(runtime, &net.devices, id, d),
                    locator: d.locator.clone(),
                    name: d.name.clone(),
                    blocked: d.blocked,
                    deny_config: d.deny_config,
                    file_grant: d.file_grant.is_some(),
                    file_limits: d.file_grant.as_ref().map(|g| (g.count, g.bytes)),
                    confirmed: d.confirmed,
                    grants: d
                        .grants
                        .iter()
                        .map(|(id, g)| PublicationView {
                            id: id.clone(),
                            label: g.label.clone(),
                        })
                        .collect(),
                });
            }
        }
        view
    }

    fn network(&self, s: &Session) -> Result<Network> {
        let vault = self.vault.read();
        if vault.locked {
            return Err(unavailable());
        }
        vault
            .records
            .networks
            .get(&s.profile)
            .filter(|n| n.matches(s))
            .cloned()
            .ok_or_else(denied)
    }

    pub(super) fn contact(
        &self,
        profile: Option<&str>,
        matches: impl Fn(&str, &Device) -> bool,
    ) -> Result<Contact> {
        let vault = self.vault.read();
        if vault.locked {
            return Err(unavailable());
        }
        let mut contact = None;
        for (pid, n) in &vault.records.networks {
            if profile.is_some_and(|p| p != pid) {
                continue;
            }
            for (id, d) in &n.devices {
                if matches(id, d) && d.confirmed && !d.blocked {
                    if contact.is_some() {
                        return Err(denied());
                    }
                    contact = Some(Contact {
                        profile: pid.clone(),
                        epoch: n.epoch.clone(),
                        id: id.clone(),
                        device: d.clone(),
                    });
                }
            }
        }
        contact.ok_or_else(denied)
    }
}

impl AppService {
    pub(super) fn trust_context(&self, profile: &str, expected: Option<u64>) -> Result<Session> {
        if self.inner.shutting_down.load(Ordering::Acquire) {
            return Err(denied());
        }
        let (generation, local) = self
            .inner
            .mesh
            .controller()
            .trust_session(profile)
            .ok_or_else(denied)?;
        if expected.is_some_and(|g| g != generation) {
            return Err(denied());
        }
        let p = self.inner.mesh.controller().profile(profile)?;
        let snapshot = self.inner.mesh.controller().snapshot();
        let net = snapshot
            .networks
            .iter()
            .find(|n| {
                n.profile_id == profile
                    && n.phase == MeshPhase::Connected
                    && n.provider == p.provider
            })
            .ok_or_else(denied)?;
        let (runtime_stamp, locator) = match p.provider {
            MeshProvider::Tailscale => {
                let id = local.filter(|id| !id.is_empty()).ok_or_else(denied)?;
                (fingerprint(&(&id, &net.dns_suffix))?, vec![id])
            }
            MeshProvider::EasyTier => ([0; 32], net.addresses.iter().take(8).cloned().collect()),
        };
        if locator.is_empty() {
            return Err(denied());
        }
        Ok(Session {
            profile: profile.to_owned(),
            generation,
            locator,
            profile_stamp: profile_stamp(&p)?,
            runtime_stamp,
        })
    }

    pub(super) fn contact_for_peer(&self, s: &Session, peer_id: &str) -> Result<Contact> {
        if peer_id.is_empty() {
            return Err(denied());
        }
        let snapshot = self.inner.mesh.controller().snapshot();
        let net = snapshot
            .networks
            .iter()
            .find(|n| n.profile_id == s.profile && n.phase == MeshPhase::Connected)
            .ok_or_else(denied)?;
        let mut peers = net.peers.iter().filter(|p| p.online && p.id == peer_id);
        let target = peers.next().ok_or_else(denied)?;
        if peers.next().is_some() {
            return Err(denied());
        }
        if net.provider == MeshProvider::Tailscale {
            return self
                .inner
                .mesh
                .trust()
                .contact(Some(&s.profile), |_, d| d.peer == peer_id);
        }
        {
            let vault = self.inner.mesh.trust().vault.read();
            if vault.locked {
                return Err(unavailable());
            }
            if let Some(saved_net) = vault.records.networks.get(&s.profile)
                && saved_net.devices.values().any(|d| {
                    d.blocked
                        && device_matches_mesh_peer(
                            MeshProvider::EasyTier,
                            &d.peer,
                            &d.locator,
                            target,
                        )
                })
            {
                return Err(denied());
            }
        }
        let contact = self.inner.mesh.trust().contact(Some(&s.profile), |_, d| {
            device_matches_mesh_peer(MeshProvider::EasyTier, &d.peer, &d.locator, target)
        })?;
        let ambiguous_online = net.peers.iter().any(|other| {
            other.online
                && other.id != peer_id
                && device_matches_mesh_peer(
                    MeshProvider::EasyTier,
                    &contact.device.peer,
                    &contact.device.locator,
                    other,
                )
        });
        if ambiguous_online {
            return Err(denied());
        }
        Ok(contact)
    }

    fn edit_trust<T>(
        &self,
        update: impl FnOnce(&mut BTreeMap<String, Network>) -> Result<T>,
    ) -> Result<T> {
        // The same directory lock is taken before profile writes. No UI lock spans disk I/O.
        // Contention timeout is retryable and must not mark an intact vault corrupted.
        let state = &self.inner.mesh.trust();
        let _write = DirectoryWriteLock::acquire(&self.inner.paths)?;
        let (revision, mut records) = {
            let current = state.vault.read();
            if current.locked {
                return Err(unavailable());
            }
            (current.revision, current.records.clone())
        };
        let _delivery = state.delivery_guard.write();
        let result = update(&mut records.networks)?;
        let bytes = serde_json::to_vec(&records).map_err(|_| unavailable())?;
        match self
            .inner
            .store
            .save_mesh_trust(&self.inner.paths, revision, &bytes)
        {
            Ok(revision) => {
                *state.vault.write() = Vault {
                    revision,
                    records,
                    locked: false,
                }
            }
            Err(err) => {
                let intact = self
                    .inner
                    .store
                    .load_mesh_trust(&self.inner.paths)
                    .and_then(|entry| match entry {
                        None => Ok((0, Records::default())),
                        Some((disk_rev, raw)) => serde_json::from_slice::<Records>(&raw)
                            .map(|r| (disk_rev, r))
                            .map_err(|_| unavailable()),
                    });
                match intact {
                    Ok((disk_rev, disk_records)) => {
                        *state.vault.write() = Vault {
                            revision: disk_rev,
                            records: disk_records,
                            locked: false,
                        };
                        return Err(err);
                    }
                    Err(_) => {
                        state.vault.write().locked = true;
                        state.close();
                        return Err(unavailable());
                    }
                }
            }
        }
        Ok(result)
    }

    pub(super) fn reset_trust_store(&self) -> Result<()> {
        let _write = DirectoryWriteLock::acquire(&self.inner.paths)?;
        let state = &self.inner.mesh.trust();
        let _delivery = state.delivery_guard.write();
        state.vault.write().locked = true;
        state.close();
        self.inner
            .store
            .reset_mesh_trust(&self.inner.paths)
            .map_err(|_| unavailable())?;
        *state.vault.write() = Vault::default();
        Ok(())
    }

    pub(super) fn network_for_trust(&self, s: &Session, pairing: bool) -> Result<Network> {
        let state = &self.inner.mesh.trust();
        if !pairing {
            return state.network(s);
        }
        if let Ok(current) = state.network(s) {
            return Ok(current);
        }
        self.edit_trust(|networks| {
            let current = self.trust_context(&s.profile, Some(s.generation))?;
            if let Some(net) = networks.get(&s.profile).filter(|n| n.matches(&current)) {
                return Ok(net.clone());
            }
            let n = Network {
                epoch: crate::util::new_id("epoch"),
                secret: crate::mesh::trust::generate_secret()?,
                profile_stamp: current.profile_stamp,
                runtime_stamp: current.runtime_stamp,
                devices: Default::default(),
            };
            networks.insert(s.profile.clone(), n.clone());
            Ok(n)
        })
    }

    pub(super) fn check_contact(&self, s: &Session, c: &Contact) -> Result<Contact> {
        let now = self.trust_context(&s.profile, Some(s.generation))?;
        let vault = self.inner.mesh.trust().vault.read();
        if vault.locked || c.profile != s.profile {
            return Err(denied());
        }
        let d = vault
            .records
            .networks
            .get(&s.profile)
            .filter(|n| n.epoch == c.epoch && n.matches(&now))
            .and_then(|n| n.devices.get(&c.id))
            .filter(|d| {
                d.confirmed
                    && !d.blocked
                    && d.key == c.device.key
                    && d.pairing_id == c.device.pairing_id
            })
            .ok_or_else(denied)?;
        Ok(Contact {
            profile: c.profile.clone(),
            id: c.id.clone(),
            epoch: c.epoch.clone(),
            device: d.clone(),
        })
    }

    pub(super) fn record_pair(&self, s: &Session, epoch: &str, device: Device) -> Result<String> {
        self.edit_trust(|networks| {
            let current = self.trust_context(&s.profile, Some(s.generation))?;
            let net = networks
                .get_mut(&s.profile)
                .filter(|n| n.epoch == epoch && n.matches(&current))
                .ok_or_else(denied)?;
            if net
                .devices
                .values()
                .any(|old| old.blocked && old.key == device.key)
            {
                return Err(denied());
            }
            if device.confirmed {
                let (id, d) = net
                    .devices
                    .iter_mut()
                    .find(|(_, d)| {
                        d.key == device.key && d.pairing_id == device.pairing_id && !d.confirmed
                    })
                    .ok_or_else(denied)?;
                d.confirmed = true;
                return Ok(id.clone());
            }
            let same_endpoint = |d: &Device| {
                d.peer == device.peer
                    || (!device.locator.is_empty()
                        && !d.locator.is_empty()
                        && d.locator.iter().any(|a| device.locator.contains(a)))
            };
            if device.peer.is_empty()
                || net
                    .devices
                    .values()
                    .any(|d| (d.confirmed || d.blocked) && d.key != device.key && same_endpoint(d))
            {
                return Err(Error::other("设备身份已变化，请核对后移除旧配对再试"));
            }
            net.devices.retain(|_, d| {
                if d.key == device.key || (!d.confirmed && !d.blocked && same_endpoint(d)) {
                    d.cancel.cancel();
                    false
                } else {
                    true
                }
            });
            if net.devices.len() >= 256 {
                return Err(Error::other("已达到设备数量上限，请先移除不再使用的设备"));
            }
            let id = crate::util::new_id("device");
            // A repaired pair must not inherit grants or a cancelled operation scope.
            net.devices.insert(
                id.clone(),
                Device {
                    cancel: Default::default(),
                    file_grant: None,
                    grants: BTreeMap::new(),
                    deny_config: false,
                    blocked: false,
                    ..device
                },
            );
            Ok(id)
        })
    }

    pub(super) fn add_publication(&self, c: &Contact, g: Publication) -> Result<()> {
        self.edit_trust(|nets| {
            let d = nets
                .get_mut(&c.profile)
                .filter(|n| n.epoch == c.epoch)
                .and_then(|n| n.devices.get_mut(&c.id))
                .filter(|d| {
                    !d.blocked
                        && !d.deny_config
                        && d.confirmed
                        && d.pairing_id == c.device.pairing_id
                        && !c.device.cancel.is_cancelled()
                })
                .ok_or_else(denied)?;
            d.grants
                .retain(|_, old| old.source != g.source || old.keys != g.keys);
            if d.grants.len() >= 32 {
                return Err(Error::other("请先撤销不再使用的定向发布"));
            }
            d.grants.insert(crate::util::new_id("grant"), g);
            Ok(())
        })
    }

    pub(super) fn files_remembered(
        &self,
        c: &Contact,
        count: usize,
        bytes: u64,
        dir: &std::path::Path,
    ) -> bool {
        !c.device.cancel.is_cancelled()
            && self
                .inner
                .mesh
                .trust()
                .contact(Some(&c.profile), |id, d| {
                    id == c.id && d.pairing_id == c.device.pairing_id
                })
                .is_ok_and(|current| {
                    current.epoch == c.epoch
                        && current.device.file_grant.is_some_and(|g| {
                            g.dir == dir && count > 0 && count <= g.count && bytes <= g.bytes
                        })
                })
    }

    pub(super) fn remember_files(
        &self,
        c: &Contact,
        count: usize,
        bytes: u64,
        dir: &std::path::Path,
    ) -> Result<()> {
        if !dir.is_absolute() || !(1..=64).contains(&count) {
            return Err(denied());
        }
        self.edit_trust(|nets| {
            let d = nets
                .get_mut(&c.profile)
                .filter(|n| n.epoch == c.epoch)
                .and_then(|n| n.devices.get_mut(&c.id))
                .filter(|d| {
                    d.confirmed
                        && !d.blocked
                        && d.pairing_id == c.device.pairing_id
                        && !c.device.cancel.is_cancelled()
                })
                .ok_or_else(denied)?;
            d.file_grant = Some(FileGrant {
                count,
                bytes,
                dir: dir.to_owned(),
            });
            Ok(())
        })
    }

    pub(super) fn clear_file_grant(&self, id: &str) -> Result<()> {
        self.edit_trust(|nets| {
            let d = nets
                .values_mut()
                .find_map(|n| n.devices.get_mut(id))
                .ok_or_else(denied)?;
            d.file_grant = None;
            d.cancel.cancel();
            d.cancel = Default::default();
            Ok(())
        })
    }

    pub(super) fn configure_access(&self, id: &str, deny: bool) -> Result<()> {
        self.edit_trust(|nets| {
            let d = nets
                .values_mut()
                .find_map(|n| n.devices.get_mut(id))
                .filter(|d| d.confirmed && !d.blocked)
                .ok_or_else(denied)?;
            d.cancel.cancel();
            d.cancel = Default::default();
            d.deny_config = deny;
            Ok(())
        })?;
        self.inner
            .mesh
            .trust()
            .queue
            .lock()
            .pending
            .retain(|_, p| p.device != id);
        Ok(())
    }

    pub(super) fn remove_trust(&self, id: &str, block: bool, grant: Option<&str>) -> Result<()> {
        let (profile, peer, locator) = self.edit_trust(|nets| {
            let (pid, net) = nets
                .iter_mut()
                .find(|(_, n)| n.devices.contains_key(id))
                .ok_or_else(denied)?;
            let target = net.devices.get_mut(id).ok_or_else(denied)?;
            let peer = target.peer.clone();
            let locator = target.locator.clone();
            if grant.is_some_and(|g| !target.grants.contains_key(g)) {
                return Err(denied());
            }
            target.cancel.cancel();
            target.cancel = Default::default();
            if let Some(g) = grant {
                net.devices
                    .get_mut(id)
                    .and_then(|d| d.grants.remove(g))
                    .ok_or_else(denied)?;
            } else if block {
                let d = net.devices.get_mut(id).ok_or_else(denied)?;
                d.grants.clear();
                d.file_grant = None;
                d.confirmed = false;
                d.blocked = true;
            } else {
                net.devices.remove(id);
            }
            Ok((pid.clone(), peer, locator))
        })?;
        if grant.is_none() {
            self.inner
                .mesh
                .tailremote_bridges()
                .clear_peer(&profile, &peer);
            if !locator.is_empty()
                && let Some(net) = self
                    .inner
                    .mesh
                    .controller()
                    .snapshot()
                    .networks
                    .into_iter()
                    .find(|n| n.profile_id == profile && n.provider == MeshProvider::EasyTier)
            {
                for p in net.peers {
                    if p.id != peer && p.addresses.iter().any(|a| locator.contains(a)) {
                        self.inner
                            .mesh
                            .tailremote_bridges()
                            .clear_peer(&profile, &p.id);
                    }
                }
            }
        }
        self.inner
            .mesh
            .trust()
            .queue
            .lock()
            .pending
            .retain(|_, p| p.view.profile != profile || p.device != id);
        Ok(())
    }

    pub(in crate::service) fn invalidate_trust(&self, profile: &str) -> Result<()> {
        let state = &self.inner.mesh.trust();
        state.queue.lock().cancel(profile);
        if !state.vault.read().records.networks.contains_key(profile) {
            return Ok(());
        }
        self.edit_trust(|nets| {
            if let Some(n) = nets.remove(profile) {
                for d in n.devices.into_values() {
                    d.cancel.cancel();
                }
            }
            Ok(())
        })
    }

    pub(in crate::service) fn refresh_trust(&self) {
        let state = &self.inner.mesh.trust();
        let live = |id: &str, g: u64| {
            self.inner
                .mesh
                .controller()
                .trust_session(id)
                .is_some_and(|s| s.0 == g)
        };
        {
            let mut q = state.queue.lock();
            q.windows
                .retain(|id, (g, t)| *t > Instant::now() && live(id, *g));
            q.pending.retain(|_, p| {
                p.expiry > Instant::now() && p.generation.is_none_or(|g| live(&p.view.profile, g))
            });
        }
        let candidates = {
            let vault = state.vault.read();
            if vault.locked || vault.records.networks.is_empty() {
                return;
            }
            vault
                .records
                .networks
                .iter()
                .map(|(p, n)| (p.clone(), n.profile_stamp, n.runtime_stamp, n.epoch.clone()))
                .collect::<Vec<_>>()
        };
        for (id, profile, runtime, epoch) in candidates {
            let changed = self
                .inner
                .mesh
                .controller()
                .profile(&id)
                .and_then(|p| profile_stamp(&p))
                .ok()
                != Some(profile)
                || self
                    .trust_context(&id, None)
                    .is_ok_and(|ctx| ctx.runtime_stamp != runtime);
            if changed {
                let _ = self.edit_trust(|nets| {
                    if !nets.get(&id).is_some_and(|n| n.epoch == epoch) {
                        return Err(denied());
                    }
                    if let Some(n) = nets.remove(&id) {
                        for d in n.devices.into_values() {
                            d.cancel.cancel();
                        }
                    }
                    Ok(())
                });
                state.queue.lock().cancel(&id);
            }
        }
    }
}
