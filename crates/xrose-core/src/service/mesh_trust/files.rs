//! Paired Taildrop operations share one authenticated connection from negotiation
//! through the saved receipt. Neither rejection nor a broken stream falls back.
use super::*;
use crate::{
    mesh::{
        inbox::{
            self, Approval, Batch, Binding, Client, Destination, DigestEvent, Manifest, Selection,
            Verified,
        },
        trust::Channel,
    },
    tasks::{TaskAction, TaskHandle, TaskKind},
};
use std::path::PathBuf;
use tokio::{
    sync::{Semaphore, mpsc},
    time::timeout,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const SHORT: Duration = Duration::from_secs(15);
const LONG: Duration = Duration::from_secs(3600);
const MAX_BYTES: u64 = 8 * 1024 * 1024 * 1024;
// A worker serializes uploads. Long receives must not consume discovery permits.
static RECEIVERS: Semaphore = Semaphore::const_new(2);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    request: String,
    node: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Offer {
    node: String,
    manifest: Manifest,
}
#[derive(Serialize, Deserialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Stage {
    Started,
    Transmitted,
    Saved,
}
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Signal {
    request: Uuid,
    batch: Uuid,
    stage: Stage,
}
impl Signal {
    fn new(approval: &Approval, stage: Stage) -> Self {
        Self {
            request: approval.request,
            batch: approval.batch,
            stage,
        }
    }
    async fn expect(&self, ch: &mut Channel) -> Result<()> {
        if &ch.recv::<Self>().await? != self {
            return Err(denied());
        }
        Ok(())
    }
}

fn supported() -> Result<()> {
    if !inbox::controlled_available() {
        return Err(Error::other("当前仅支持原生 Taildrop，未启用受控收发"));
    }
    Ok(())
}
fn check_identity(identity: &Identity, request: &str, target: &str) -> Result<()> {
    if identity.request != request || target.is_empty() || identity.node != target {
        return Err(denied());
    }
    Ok(())
}
fn controlled_binding(s: &Session) -> Binding {
    Binding {
        generation: s.generation,
        connection: Uuid::new_v4(),
    }
}
fn check_offer(offer: &Offer, request: &str, peer: &str) -> Result<u64> {
    if offer.node != peer
        || peer.is_empty()
        || offer.manifest.request.simple().to_string() != request
    {
        return Err(denied());
    }
    offer.manifest.validate(64, MAX_BYTES)
}

impl AppService {
    fn taildrop_session(&self, s: &Session) -> Result<String> {
        supported()?;
        let fresh = self.trust_context(&s.profile, Some(s.generation))?;
        if self.inner.mesh.controller().profile(&s.profile)?.provider != MeshProvider::Tailscale
            || fresh.locator != s.locator
            || fresh.locator.len() != 1
        {
            return Err(denied());
        }
        Ok(fresh.locator[0].clone())
    }
    fn check_file_peer(&self, s: &Session, c: &Contact, sending: bool) -> Result<()> {
        if c.device.cancel.is_cancelled() || self.check_contact(s, c)?.device.peer != c.device.peer
        {
            return Err(denied());
        }
        let snapshot = self.inner.mesh.controller().snapshot();
        let net = snapshot
            .networks
            .iter()
            .find(|n| n.profile_id == s.profile && n.provider == MeshProvider::Tailscale)
            .ok_or_else(denied)?;
        let peer = net
            .peers
            .iter()
            .find(|p| p.id == c.device.peer)
            .ok_or_else(denied)?;
        if !peer.online || (sending && !peer.can_receive_files) {
            return Err(Error::other("目标设备离线或不支持 Taildrop"));
        }
        Ok(())
    }
    fn file_destination(&self, s: &Session) -> Result<PathBuf> {
        self.taildrop_session(s)?;
        let destination = self
            .inner
            .mesh
            .controller()
            .profile(&s.profile)?
            .tailscale
            .effective_taildrop_directory(&self.inner.paths);
        let snapshot = self.inner.mesh.controller().snapshot();
        let shown = snapshot
            .networks
            .iter()
            .find(|n| n.profile_id == s.profile)
            .and_then(|n| n.taildrop_dir.as_deref())
            .ok_or_else(denied)?;
        if destination != std::path::Path::new(shown) {
            return Err(denied());
        }
        Ok(destination)
    }
    pub(in crate::service) fn mesh_controlled_send(
        &self,
        profile: String,
        peer: String,
        files: Vec<PathBuf>,
    ) {
        self.trust_task(OpKind::MeshFileSend, move |service| async move {
            supported()?;
            let s = service.trust_context(&profile, None)?;
            let c = service
                .inner
                .mesh
                .trust()
                .contact(Some(&profile), |_, d| d.peer == peer)?;
            let task = service.inner.shell.tasks().start(
                TaskKind::TaildropSend,
                "受控文件发送",
                "正在核对设备…",
                true,
            );
            let result = tokio::select! {
                biased;
                _ = task.token().cancelled() => Err(denied()),
                _ = c.device.cancel.cancelled() => Err(denied()),
                result = timeout(LONG, service.send_files(&s, &c, files, &task)) => {
                    result.map_err(|_| denied()).and_then(|v| v)
                }
            };
            if result.is_ok() {
                task.complete("对端已保存文件", None);
                service.trust_event(Action::Files, Decision::Completed);
            } else {
                task.fail("文件发送未完成，请核对设备和接收许可");
                service.trust_event(Action::Files, Decision::Failed);
            }
            result
        });
    }
    async fn send_files(
        &self,
        s: &Session,
        c: &Contact,
        files: Vec<PathBuf>,
        task: &TaskHandle,
    ) -> Result<()> {
        let node = self.taildrop_session(s)?;
        self.check_file_peer(s, c, true)?;
        let stream = self.trust_connect(s, &c.device.peer, false).await?;
        let network = self.network_for_trust(s, false)?;
        let mut ch =
            Channel::handshake(stream, true, &network.secret, Some(&c.device.key), false).await?;
        if ch.peer_key() != c.device.key {
            return Err(denied());
        }
        self.check_file_peer(s, c, true)?;
        let binding = controlled_binding(s);
        let request_id = Uuid::new_v4();
        let request = request_id.simple().to_string();
        let identity: Identity = timeout(SHORT, async {
            ch.send(&protocol::List {
                pairing_id: c.device.pairing_id.clone(),
                request: request.clone(),
                files: true,
            })
            .await?;
            ch.recv().await
        })
        .await
        .map_err(|_| denied())??;
        check_identity(&identity, &request, &c.device.peer)?;
        let (ctx, pinned, local) = (s.clone(), c.device.peer.clone(), binding.clone());
        let selected = self
            .trust_blocking(move |service| {
                Client::connect(
                    service.inner.mesh.controller(),
                    &ctx.profile,
                    ctx.generation,
                )?;
                Selection::for_request(request_id, local, &pinned, &identity.node, files)
            })
            .await?;
        let total = selected.manifest().validate(64, MAX_BYTES)?;
        let count = selected.manifest().entries.len();
        self.check_file_peer(s, c, true)?;
        task.set_detail("等待对端批准文件清单…");
        let approval: Approval = timeout(WAIT + SHORT, async {
            ch.send(&Offer {
                node,
                manifest: selected.manifest().clone(),
            })
            .await?;
            ch.recv().await
        })
        .await
        .map_err(|_| denied())??;
        approval.check(selected.manifest())?;
        let start_by = Instant::now() + Duration::from_secs(30);
        self.check_file_peer(s, c, true)?;
        timeout(SHORT, ch.send(&Signal::new(&approval, Stage::Started)))
            .await
            .map_err(|_| denied())??;
        task.set_items(0, count as u32, "正在发送文件…");
        let (tx, mut rx) = mpsc::channel::<(DigestEvent, oneshot::Sender<()>)>(1);
        let (ctx, contact, accepted) = (s.clone(), c.clone(), approval.clone());
        let stop = CancellationToken::new();
        let _stop = stop.clone().drop_guard();
        // A cancelled async owner drops both the stop guard and the digest receiver.
        // A blocking worker can then neither send new chunks nor acknowledge FileDone.
        let transfer = self.trust_blocking(move |service| {
            let mut client = Client::connect(
                service.inner.mesh.controller(),
                &ctx.profile,
                ctx.generation,
            )?;
            let mut started = false;
            selected.send(
                &mut client,
                accepted,
                |target| {
                    if stop.is_cancelled()
                        || (!started && Instant::now() >= start_by)
                        || target != contact.device.peer
                    {
                        return Err(denied());
                    }
                    if !started {
                        service.check_file_peer(&ctx, &contact, true)?;
                        started = true;
                    }
                    if contact.device.cancel.is_cancelled() {
                        return Err(denied());
                    }
                    Ok(binding.clone())
                },
                |event| {
                    let (reply, ack) = oneshot::channel();
                    tx.blocking_send((event.clone(), reply))
                        .map_err(|_| denied())?;
                    ack.blocking_recv().map_err(|_| denied())
                },
            )
        });
        tokio::pin!(transfer);
        let mut bytes = 0;
        for index in 0..count {
            let (event, reply) = tokio::select! {
                biased;
                _=ch.closed()=>return Err(denied()),
                result=&mut transfer=>{result?;return Err(denied());},
                event=rx.recv()=>event.ok_or_else(denied)?,
            };
            self.check_file_peer(s, c, true)?;
            task.set_detail("正在核对文件摘要…");
            let ack: DigestEvent = timeout(Duration::from_secs(8), async {
                ch.send(&event).await?;
                ch.recv().await
            })
            .await
            .map_err(|_| denied())??;
            if event != ack {
                return Err(denied());
            }
            reply.send(()).map_err(|_| denied())?;
            bytes += event.bytes;
            task.set_progress(bytes, Some(total), None);
            task.set_items((index + 1) as u32, count as u32, "正在发送文件…");
        }
        tokio::select! { _=ch.closed()=>return Err(denied()), result=&mut transfer=>result?, }
        self.check_file_peer(s, c, true)?;
        task.set_detail("等待对端保存文件…");
        timeout(SHORT, ch.send(&Signal::new(&approval, Stage::Transmitted)))
            .await
            .map_err(|_| denied())??;
        Signal::new(&approval, Stage::Saved).expect(&mut ch).await
    }
    pub(super) async fn receive_files(
        &self,
        s: &Session,
        c: &Contact,
        mut ch: Channel,
        request: String,
    ) -> Result<()> {
        let node = self.taildrop_session(s)?;
        self.check_file_peer(s, c, false)?;
        if ch.peer_key() != c.device.key {
            return Err(denied());
        }
        let offer: Offer = timeout(SHORT, async {
            ch.send(&Identity {
                request: request.clone(),
                node,
            })
            .await?;
            ch.recv().await
        })
        .await
        .map_err(|_| denied())??;
        let total = check_offer(&offer, &request, &c.device.peer)?;
        let count = offer.manifest.entries.len();
        let destination = self.file_destination(s)?;
        let planned = destination.clone();
        let folder = self
            .trust_blocking(move |_| Destination::inspect(&planned))
            .await?;
        let remembered = self.files_remembered(c, count, total, &destination);
        let remember = if remembered {
            self.trust_event(Action::Files, Decision::Remembered);
            false
        } else {
            let kind = RequestKind::Files {
                manual: false,
                entries: offer
                    .manifest
                    .entries
                    .iter()
                    .map(|e| (e.name.clone(), e.size))
                    .collect(),
            };
            let answer = tokio::select! {
                biased;
                _=ch.closed()=>return Err(denied()),
                answer=self.prompt(&s.profile,Some(s.generation),&c.id,&c.device.name,kind,Instant::now()+WAIT)=>answer?,
            };
            if !answer.keys.is_empty() {
                return Err(denied());
            }
            answer.remember
        };
        let start_by = Instant::now() + Duration::from_secs(30);
        let _slot = RECEIVERS.try_acquire().map_err(|_| denied())?;
        self.check_file_peer(s, c, false)?;
        let (ctx, dir, owner) = (s.clone(), destination.clone(), c.clone());
        let directory = self
            .trust_blocking(move |service| {
                Client::connect(
                    service.inner.mesh.controller(),
                    &ctx.profile,
                    ctx.generation,
                )?;
                if service.file_destination(&ctx)? != dir {
                    return Err(denied());
                }
                let folder = folder.confirm()?;
                if remember {
                    service.remember_files(&owner, count, total, &dir)?;
                }
                Ok(folder)
            })
            .await?;
        self.check_file_peer(s, c, false)?;
        if remembered && !self.files_remembered(c, count, total, &destination) {
            return Err(denied());
        }
        let binding = controlled_binding(s);
        let mut batch = Batch::approve(binding.clone(), offer.manifest, 64, MAX_BYTES)?;
        let approval = batch.approval().clone();
        if Instant::now() >= start_by {
            return Err(denied());
        }
        tokio::time::timeout_at(start_by.into(), async {
            ch.send(&approval).await?;
            Signal::new(&approval, Stage::Started).expect(&mut ch).await
        })
        .await
        .map_err(|_| denied())??;
        let task = self.inner.shell.tasks().start(
            TaskKind::TaildropReceive,
            "受控文件接收",
            "正在暂存文件…",
            true,
        );
        let stopped = task.token().child_token();
        let _guard = stopped.clone().drop_guard();
        let receive = async {
            for i in 0..count {
                let event: DigestEvent = ch.recv().await?;
                self.check_file_peer(s, c, false)?;
                batch.digest(&binding, event.clone())?;
                timeout(Duration::from_secs(8), ch.send(&event))
                    .await
                    .map_err(|_| denied())??;
                task.set_items((i + 1) as u32, count as u32, "正在核对暂存文件…");
            }
            timeout(
                SHORT,
                Signal::new(&approval, Stage::Transmitted).expect(&mut ch),
            )
            .await
            .map_err(|_| denied())??;
            let transfer = async {
                // The worker may already have completed any subset before the digest arrived.
                let mut seen = BTreeSet::new();
                let deadline = Instant::now() + WAIT;
                while !batch.ready() {
                    self.check_file_peer(s, c, false)?;
                    if Instant::now() >= deadline {
                        return Err(denied());
                    }
                    let (ctx, known) = (s.clone(), seen.clone());
                    let pending = self
                        .trust_blocking(move |service| {
                            let mut client = Client::connect(
                                service.inner.mesh.controller(),
                                &ctx.profile,
                                ctx.generation,
                            )?;
                            client
                                .list()?
                                .into_iter()
                                .filter(|id| !known.contains(id))
                                .map(|id| client.verify(id))
                                .collect::<Result<Vec<_>>>()
                        })
                        .await;
                    if let Ok(files) = pending {
                        for file in files {
                            seen.insert(file.id());
                            if approval.includes(&file.name) {
                                batch.completed(&binding, file)?;
                            }
                        }
                    }
                    if !batch.ready() {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                }
                let releases = batch.finish(&binding)?;
                let (ctx, contact, path, stop) =
                    (s.clone(), c.clone(), destination.clone(), stopped.clone());
                task.set_detail("正在保存已核验的文件…");
                self.trust_blocking(move |service| {
                    let mut client = Client::connect(
                        service.inner.mesh.controller(),
                        &ctx.profile,
                        ctx.generation,
                    )?;
                    for release in releases {
                        if stop.is_cancelled() {
                            return Err(denied());
                        }
                        let saved = release.deliver(&mut client, &directory, || {
                            let guard = service.inner.mesh.trust().delivery_guard.read();
                            service.check_file_peer(&ctx, &contact, false)?;
                            if stop.is_cancelled()
                                || service.file_destination(&ctx)? != path
                                || (remembered
                                    && !service.files_remembered(&contact, count, total, &path))
                            {
                                return Err(denied());
                            }
                            Ok(guard)
                        })?;
                        if saved.cleanup_pending {
                            let _ = client.confirm_saved(&saved);
                        }
                    }
                    Ok(())
                })
                .await
            };
            tokio::select! {biased; _=ch.closed()=>return Err(denied()), result=transfer=>result?, }
            timeout(SHORT, ch.send(&Signal::new(&approval, Stage::Saved)))
                .await
                .map_err(|_| denied())?
        };
        let result = tokio::select! {
            biased;
            _=task.token().cancelled()=>Err(denied()),
            result=timeout(LONG,receive)=>result.map_err(|_|denied()).and_then(|v|v),
        };
        if result.is_ok() {
            task.complete(
                "文件已保存",
                destination.to_str().map(|path| TaskAction::OpenDir {
                    path: path.to_owned(),
                }),
            );
        } else {
            task.fail("文件接收未完成，请检查暂存收件和目标目录");
        }
        result
    }

    /// Native arrivals have no authenticated sender ID. The only available grant is
    /// an explicit local action on this exact item; no remembered rule participates.
    pub fn review_mesh_inbox(&self, profile: &str) {
        let profile = profile.to_owned();
        self.trust_task(OpKind::MeshFileReview, move |service| async move {
            supported()?;
            let s = service.trust_context(&profile, None)?;
            let path = service.file_destination(&s)?;
            let ctx = s.clone();
            let files = service
                .trust_blocking(move |service| {
                    let mut client = Client::connect(
                        service.inner.mesh.controller(),
                        &ctx.profile,
                        ctx.generation,
                    )?;
                    client
                        .list()?
                        .into_iter()
                        .map(|id| client.verify(id))
                        .collect::<Result<Vec<_>>>()
                })
                .await?;
            if files.is_empty() {
                service.toast(ToastLevel::Info, "没有待处理的暂存文件");
            }
            for file in files {
                service.review_staged(&s, file, path.clone()).await?;
            }
            Ok(())
        });
    }
    async fn review_staged(&self, s: &Session, file: Verified, path: PathBuf) -> Result<()> {
        // A missing or inaccessible destination must not prevent explicit deletion.
        let planned = path.clone();
        let folder = self
            .trust_blocking(move |_| Destination::inspect(&planned))
            .await;
        let kind = RequestKind::Files {
            entries: vec![(file.name.clone(), file.size)],
            manual: true,
        };
        let answer = self
            .prompt(
                &s.profile,
                Some(s.generation),
                "manual-file",
                "原生传输（来源未核验）",
                kind,
                Instant::now() + WAIT,
            )
            .await?;
        let delete = manual_delete(&answer)?;
        let start_by = Instant::now() + Duration::from_secs(30);
        let ctx = s.clone();
        self.trust_blocking(move |service| {
            let mut client = Client::connect(
                service.inner.mesh.controller(),
                &ctx.profile,
                ctx.generation,
            )?;
            service.taildrop_session(&ctx)?;
            if Instant::now() >= start_by {
                return Err(denied());
            }
            if delete {
                return client.delete(file.id());
            }
            if service.file_destination(&ctx)? != path {
                return Err(denied());
            }
            let directory = folder?.confirm()?;
            let name = file.name.clone();
            let release = client.manual_release(file, name)?;
            let saved = release.deliver(&mut client, &directory, || {
                let guard = service.inner.mesh.trust().delivery_guard.read();
                if service.file_destination(&ctx)? != path {
                    return Err(denied());
                }
                Ok(guard)
            })?;
            if saved.cleanup_pending {
                let _ = client.confirm_saved(&saved);
            }
            Ok(())
        })
        .await?;
        self.trust_event(Action::Files, Decision::Completed);
        self.toast(
            ToastLevel::Success,
            if delete {
                "已删除暂存文件"
            } else {
                "文件已保存"
            },
        );
        Ok(())
    }
}

fn manual_delete(answer: &Answer) -> Result<bool> {
    if answer.remember || answer.keys.iter().any(|k| k != "delete") {
        return Err(denied());
    }
    Ok(answer.keys.contains("delete"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::inbox::Entry;

    fn offer() -> Offer {
        Offer {
            node: "sender".into(),
            manifest: Manifest {
                request: Uuid::new_v4(),
                batch: Uuid::new_v4(),
                entries: vec![Entry {
                    name: "note.txt".into(),
                    size: 12,
                }],
            },
        }
    }
    #[test]
    fn controlled_route_never_negotiates_on_unverified_builds() {
        assert!(supported().unwrap_err().to_string().contains("原生"));
    }
    #[test]
    fn file_offer_binds_both_nodes_and_the_authenticated_request() {
        let mut offer = offer();
        let request = offer.manifest.request.simple().to_string();
        let reply = Identity {
            node: "receiver".into(),
            request: request.clone(),
        };
        check_identity(&reply, &request, "receiver").unwrap();
        assert!(check_identity(&reply, &request, "other").is_err());
        assert!(check_identity(&reply, "other", "receiver").is_err());
        assert_eq!(check_offer(&offer, &request, "sender").unwrap(), 12);
        assert!(check_offer(&offer, "other", "sender").is_err());
        assert!(check_offer(&offer, &request, "other").is_err());
        offer.manifest.entries[0].size = MAX_BYTES + 1;
        assert!(check_offer(&offer, &request, "sender").is_err());
        offer.manifest.entries[0].size = 1;
        offer.manifest.entries[0].name = "../name".into();
        assert!(check_offer(&offer, &request, "sender").is_err());
    }
    #[test]
    fn sender_completion_is_not_a_saved_receipt() {
        let manifest = offer().manifest;
        let approved = Approval {
            request: manifest.request,
            batch: manifest.batch,
            names: vec![Uuid::new_v4()],
        };
        approved.check(&manifest).unwrap();
        let saved = Signal::new(&approved, Stage::Saved);
        let sent = Signal::new(&approved, Stage::Transmitted);
        assert!(sent != saved);
        let mut foreign = approved.clone();
        foreign.batch = Uuid::new_v4();
        assert!(foreign.check(&manifest).is_err());
        assert!(Signal::new(&foreign, Stage::Saved) != saved);
        let wire = serde_json::to_string(&saved).unwrap();
        assert!(!wire.contains("note.txt"));
        assert!(serde_json::from_str::<Signal>(&wire).unwrap() == saved);
    }
    #[test]
    fn manual_release_does_not_remember_or_accept_extra_actions() {
        let mut answer = Answer {
            keys: BTreeSet::new(),
            remember: false,
        };
        assert!(!manual_delete(&answer).unwrap());
        answer.keys.insert("delete".into());
        assert!(manual_delete(&answer).unwrap());
        answer.keys.insert("extra".into());
        assert!(manual_delete(&answer).is_err());
        answer.keys.clear();
        answer.remember = true;
        assert!(manual_delete(&answer).is_err());
    }
}
