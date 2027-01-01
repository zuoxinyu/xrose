//! One operation per authenticated connection. No implicit legacy fallback.
use super::state::Device;
use super::*;
use crate::mesh::{
    sync::{self, data::Bundle},
    trust::Channel,
};
use tokio::{net::TcpStream, sync::OwnedSemaphorePermit, time::timeout};

const SHORT: Duration = Duration::from_secs(15);
const READ: Duration = Duration::from_secs(150);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PairConfirm {
    pairing_id: Option<String>,
    locator: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    pairing_id: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct List {
    pub(super) pairing_id: String,
    pub(super) request: String,
    pub(super) files: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Offers {
    request: String,
    items: Vec<PublicationView>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fetch {
    request: String,
    grant: Option<String>,
}

struct PairSlot<'a> {
    state: &'a State,
    profile: String,
    incoming: bool,
    expiry: Instant,
}
impl Drop for PairSlot<'_> {
    fn drop(&mut self) {
        let mut q = self.state.queue.lock();
        q.pairing.remove(&self.profile);
        if self.incoming {
            q.windows.remove(&self.profile);
        }
    }
}

struct RequestSlot<'a>(&'a Mutex<Queue>, (String, String));
impl Drop for RequestSlot<'_> {
    fn drop(&mut self) {
        self.0.lock().active.remove(&self.1);
    }
}

impl State {
    fn request_slot(&self, device: &str, request: &str) -> Result<RequestSlot<'_>> {
        let mut q = self.queue.lock();
        let now = Instant::now();
        q.requests.retain(|_, t| *t > now);
        let key = (device.to_owned(), request.to_owned());
        if q.requests.len() >= 2048
            || q.requests.contains_key(&key)
            || q.active.len() >= MAX_PENDING
            || q.active.iter().filter(|(d, _)| d == device).count() >= MAX_PER_DEVICE
        {
            return Err(denied());
        }

        q.active.insert(key.clone());
        q.requests
            .insert(key.clone(), now + Duration::from_secs(600));
        Ok(RequestSlot(&self.queue, key))
    }

    fn pairing_slot(&self, s: &Session, incoming: bool) -> Result<PairSlot<'_>> {
        let now = Instant::now();
        let mut q = self.queue.lock();
        let expiry = if incoming {
            q.window(&s.profile, s.generation, now).ok_or_else(denied)?
        } else {
            now + WAIT
        };
        if !q.pairing.insert(s.profile.clone()) {
            return Err(Error::other("此网络已有配对正在进行"));
        }
        Ok(PairSlot {
            state: self,
            profile: s.profile.clone(),
            incoming,
            expiry,
        })
    }
}

impl AppService {
    pub fn pair_mesh_device(&self, profile: &str, peer: &str) {
        let (profile, peer) = (profile.to_owned(), peer.to_owned());
        self.trust_task(
            OpKind::MeshPair(profile.clone()),
            move |service| async move {
                let s = service.trust_context(&profile, None)?;
                let slot = service.inner.mesh.trust().pairing_slot(&s, false)?;
                let stream = service.trust_connect(&s, &peer, true).await?;
                service
                    .pair_channel(&s, stream, Some(&peer), slot, None)
                    .await
            },
        );
    }

    pub fn request_mesh_configuration(&self, profile: &str, peer: &str) {
        let (profile, peer) = (profile.to_owned(), peer.to_owned());
        self.trust_task(OpKind::MeshSync, move |service| async move {
            if service.sync_view().review.is_some() {
                return Err(Error::other("请先处理待合并的配置"));
            }
            let active = service
                .active_profile_id()
                .ok_or_else(|| Error::other("请先选择本地配置"))?;
            let s = service.trust_context(&profile, None)?;
            let c = service.contact_for_peer(&s, &peer)?;
            let stream = service.trust_connect(&s, &peer, false).await?;
            let data = service.pull(&s, &c, stream).await?;
            service.check_contact(&s, &c)?;
            service.install_mesh_review(profile, peer, active, data)
        });
    }

    pub(super) async fn trust_connect(
        &self,
        s: &Session,
        peer: &str,
        pairing: bool,
    ) -> Result<TcpStream> {
        let target = self.sync_target(&s.profile, peer)?;
        timeout(SHORT, async {
            let mut stream = target.connect().await?;
            self.trust_context(&s.profile, Some(s.generation))?;
            if self.sync_target(&s.profile, peer)? != target {
                return Err(denied());
            }
            sync::request_trust(&mut stream, pairing).await?;
            Ok(stream)
        })
        .await
        .map_err(|_| Error::other("连接超时，请确认对端在线"))?
    }

    pub(in crate::service) async fn accept_mesh_trust(
        &self,
        profile: String,
        generation: u64,
        stream: TcpStream,
        pairing: bool,
        permit: OwnedSemaphorePermit,
    ) {
        let Ok(s) = self.trust_context(&profile, Some(generation)) else {
            return;
        };
        if pairing {
            let Ok(slot) = self.inner.mesh.trust().pairing_slot(&s, true) else {
                return;
            };
            let _ = self
                .pair_channel(&s, stream, None, slot, Some(permit))
                .await;
        } else {
            let _ = self.serve_configuration(&s, stream, permit).await;
        }
    }

    async fn pair_channel(
        &self,
        s: &Session,
        stream: TcpStream,
        target: Option<&str>,
        slot: PairSlot<'_>,
        permit: Option<OwnedSemaphorePermit>,
    ) -> Result<()> {
        let ctx = s.clone();
        let net = self
            .trust_blocking(move |service| service.network_for_trust(&ctx, true))
            .await?;
        self.check_pair_window(s, &slot)?;
        let mut ch = Channel::handshake(stream, target.is_some(), &net.secret, None, true)
            .await
            .map_err(|_| Error::other("配对未建立，请确认对端已开启允许配对"))?;
        drop(permit);
        self.check_pair_window(s, &slot)?;
        let key = ch.peer_key();
        if net.devices.values().any(|d| d.key == key && d.blocked) {
            return Err(denied());
        }
        let target_peer = target.and_then(|id| {
            self.inner
                .mesh
                .controller()
                .snapshot()
                .networks
                .into_iter()
                .find(|n| n.profile_id == s.profile)
                .and_then(|n| {
                    n.peers
                        .into_iter()
                        .find(|p| p.id == id)
                        .map(|p| (n.provider, p))
                })
        });
        if let Some(peer) = target
            && net.devices.values().any(|d| {
                (d.confirmed || d.blocked)
                    && d.key != key
                    && (d.peer == peer
                        || target_peer.as_ref().is_some_and(|(provider, p)| {
                            super::state::device_matches_mesh_peer(
                                *provider, &d.peer, &d.locator, p,
                            )
                        }))
            })
        {
            return Err(Error::other("设备身份已变化，请核对后移除旧配对再试"));
        }
        let label = target_peer
            .map(|(_, p)| p.name)
            .unwrap_or_else(|| "待核对设备".into());
        let approval = self.prompt(
            &s.profile,
            Some(s.generation),
            &s.profile,
            &label,
            RequestKind::Pair {
                verification: ch.verification(),
            },
            slot.expiry,
        );
        tokio::pin!(approval);
        // An early frame can be the other user confirming first; EOF retires our prompt.
        // Only peek in the select, never cancel a partially decrypted record.
        let early: Option<PairConfirm> = tokio::select! {
            result=&mut approval=>{ result?; None },
            _=ch.closed()=>{
                let peer=timeout(SHORT,ch.recv()).await.map_err(|_|denied())??;
                tokio::select! {
                    biased;
                    result = &mut approval => { result?; }
                    _ = ch.closed() => return Err(denied()),
                }
                Some(peer)
            }
        };
        self.check_pair_window(s, &slot)?;
        // Only send a locator after the user has compared the transcript on both screens.
        let pairing_id = target.map(|_| uuid::Uuid::new_v4().simple().to_string());
        let confirm = PairConfirm {
            pairing_id: pairing_id.clone(),
            locator: s.locator.clone(),
        };
        let remote: PairConfirm = tokio::time::timeout_at(slot.expiry.into(), async {
            ch.send(&confirm).await?;
            match early {
                Some(peer) => Ok(peer),
                None => ch.recv().await,
            }
        })
        .await
        .map_err(|_| denied())??;
        let id = match (pairing_id, remote.pairing_id) {
            (Some(id), None) | (None, Some(id))
                if id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                id
            }
            _ => return Err(denied()),
        };
        self.check_pair_window(s, &slot)?;
        let (peer, locator, name) = self.paired_peer(s, target, &remote.locator)?;
        let mut device = Device {
            key,
            pairing_id: id.clone(),
            peer,
            locator,
            name,
            confirmed: false,
            blocked: false,
            deny_config: false,
            file_grant: None,
            cancel: Default::default(),
            grants: BTreeMap::new(),
        };
        let (ctx, epoch, staged) = (s.clone(), net.epoch.clone(), device.clone());
        self.trust_blocking(move |service| service.record_pair(&ctx, &epoch, staged))
            .await?;
        let ack: Saved = timeout(SHORT, async {
            ch.send(&Saved {
                pairing_id: id.clone(),
            })
            .await?;
            ch.recv().await
        })
        .await
        .map_err(|_| denied())??;
        if ack.pairing_id != id {
            return Err(denied());
        }
        self.check_pair_window(s, &slot)?;
        device.confirmed = true;
        let ctx = s.clone();
        self.trust_blocking(move |service| service.record_pair(&ctx, &net.epoch, device))
            .await?;
        self.toast(ToastLevel::Success, "设备已配对，尚未授予访问权限");
        Ok(())
    }

    fn check_pair_window(&self, s: &Session, slot: &PairSlot<'_>) -> Result<()> {
        self.trust_context(&s.profile, Some(s.generation))?;
        let now = Instant::now();
        if slot.expiry <= now
            || (slot.incoming
                && slot
                    .state
                    .queue
                    .lock()
                    .window(&s.profile, s.generation, now)
                    != Some(slot.expiry))
        {
            return Err(denied());
        }
        Ok(())
    }

    fn paired_peer(
        &self,
        s: &Session,
        target: Option<&str>,
        locator: &[String],
    ) -> Result<(String, Vec<String>, String)> {
        if locator.is_empty()
            || locator.len() > 8
            || locator.iter().any(|s| s.is_empty() || s.len() > 256)
        {
            return Err(denied());
        }
        let snapshot = self.inner.mesh.controller().snapshot();
        let net = snapshot
            .networks
            .iter()
            .find(|n| n.profile_id == s.profile)
            .ok_or_else(denied)?;
        let mut peers = net.peers.iter().filter(|p| {
            p.online
                && match net.provider {
                    MeshProvider::Tailscale => locator.len() == 1 && locator[0] == p.id,
                    MeshProvider::EasyTier => p.addresses.iter().any(|a| locator.contains(a)),
                }
        });
        let peer = peers.next().ok_or_else(denied)?;
        if peers.next().is_some() || target.is_some_and(|id| id != peer.id) {
            return Err(denied());
        }
        let pinned_locator = match net.provider {
            MeshProvider::Tailscale => vec![peer.id.clone()],
            MeshProvider::EasyTier => peer
                .addresses
                .iter()
                .filter(|a| locator.contains(a))
                .take(8)
                .cloned()
                .collect(),
        };
        if pinned_locator.is_empty() {
            return Err(denied());
        }
        Ok((peer.id.clone(), pinned_locator, safe_name(&peer.name)))
    }

    async fn pull(&self, s: &Session, c: &Contact, stream: TcpStream) -> Result<Bundle> {
        self.check_contact(s, c)?;
        let net = self.network_for_trust(s, false)?;
        let mut ch = Channel::handshake(stream, true, &net.secret, Some(&c.device.key), false)
            .await
            .map_err(|_| Error::other("无法核对设备身份，请检查配对状态"))?;
        if ch.peer_key() != c.device.key {
            return Err(denied());
        }
        self.check_contact(s, c)?;
        let request = uuid::Uuid::new_v4().simple().to_string();
        let offers: Offers = timeout(SHORT, async {
            ch.send(&List {
                pairing_id: c.device.pairing_id.clone(),
                request: request.clone(),
                files: false,
            })
            .await?;
            ch.recv().await
        })
        .await
        .map_err(|_| denied())?
        .map_err(|_| Error::other("配对未完成或已失效，请重新配对"))?;
        if offers.request != request
            || offers.items.len() > 32
            || offers
                .items
                .iter()
                .any(|i| i.label.len() > 320 || i.id.len() > 128)
        {
            return Err(denied());
        }
        let grant = if offers.items.is_empty() {
            None
        } else {
            let mut items = offers.items;
            for item in &mut items {
                item.label = safe_name(&item.label);
            }
            let answer = tokio::select! {
                _=ch.closed()=>return Err(denied()),
                a=self.prompt(&s.profile,Some(s.generation),&c.id,&c.device.name,RequestKind::Choose{offers:items},Instant::now()+WAIT)=>a?,
            };
            if answer.keys.len() > 1 {
                return Err(denied());
            }
            answer.keys.into_iter().next()
        };
        self.check_contact(s, c)?;
        let data: Bundle = timeout(READ, async {
            ch.send(&Fetch { request, grant }).await?;
            ch.recv().await
        })
        .await
        .map_err(|_| Error::other("等待共享超时，请重新请求"))?
        .map_err(|_| denied())?;
        data.validate()?;
        Ok(data)
    }

    async fn serve_configuration(
        &self,
        s: &Session,
        stream: TcpStream,
        permit: OwnedSemaphorePermit,
    ) -> Result<()> {
        let net = self.network_for_trust(s, false)?;
        let mut ch = Channel::handshake(stream, false, &net.secret, None, false).await?;
        let c = self
            .inner
            .mesh
            .trust()
            .contact(Some(&s.profile), |_, d| d.key == ch.peer_key())?;
        let list: List = timeout(SHORT, ch.recv()).await.map_err(|_| denied())??;
        drop(permit);
        if (!list.files && c.device.deny_config)
            || (list.files && !crate::mesh::inbox::controlled_available())
            || list.pairing_id != c.device.pairing_id
            || list.request.len() != 32
            || !list.request.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(denied());
        }
        let _slot = self.inner.mesh.trust().request_slot(&c.id, &list.request)?;
        let action = if list.files {
            Action::Files
        } else {
            Action::Read
        };
        let result = tokio::select! {
            biased;
            _=c.device.cancel.cancelled()=>Err(denied()),
            result=async {
                if list.files {self.receive_files(s,&c,ch,list.request).await}
                else {self.disclose_configuration(s,&c,list,ch).await}
            }=>result,
        };
        self.trust_event(
            action,
            if result.is_ok() {
                Decision::Completed
            } else {
                Decision::Failed
            },
        );
        result
    }

    async fn disclose_configuration(
        &self,
        s: &Session,
        contact: &Contact,
        list: List,
        mut ch: Channel,
    ) -> Result<()> {
        let c = self.check_contact(s, contact)?;
        if c.device.deny_config {
            return Err(denied());
        }
        let owner = c.clone();
        let items = self
            .trust_blocking(move |service| service.publications(&owner))
            .await?;
        let offers = Offers {
            request: list.request,
            items,
        };
        self.check_contact(s, &c)?;
        let fetch: Fetch = timeout(READ, async {
            ch.send(&offers).await?;
            ch.recv().await
        })
        .await
        .map_err(|_| denied())??;
        if fetch.request != offers.request {
            return Err(denied());
        }
        let c = self.check_contact(s, &c)?;
        let data = if let Some(id) = fetch.grant.as_ref() {
            if !offers.items.iter().any(|g| &g.id == id) {
                return Err(denied());
            }
            let grant = c.device.grants.get(id).ok_or_else(denied)?.clone();
            self.trust_event(Action::Read, Decision::Remembered);
            self.trust_blocking(move |service| service.publication_data(&grant))
                .await?
        } else {
            tokio::select! {
                _=ch.closed()=>return Err(denied()),
                answer=self.select_configuration(&c,Some(s))=>answer?,
            }
        };
        let current = self.check_contact(s, &c)?;
        if current.device.deny_config
            || contact.device.cancel.is_cancelled()
            || fetch
                .grant
                .as_ref()
                .is_some_and(|id| !current.device.grants.contains_key(id))
        {
            return Err(denied());
        }
        timeout(SHORT, ch.send(&data))
            .await
            .map_err(|_| denied())??;
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
