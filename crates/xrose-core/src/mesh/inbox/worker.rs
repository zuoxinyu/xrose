//! Controlled worker adapter. The native gRPC stream and its snapshot remain separate.
use super::*;
use crate::mesh::inbox::{Command as Control, Reply, Response, Store, upload::Upload};
use std::sync::atomic::{AtomicU32, Ordering};
use tokio::sync::mpsc;
use uuid::Uuid;

pub(super) struct Staging {
    store: Mutex<Store>,
    waiting: AtomicU32,
}

impl Staging {
    fn new(store: Store) -> Self {
        let waiting = AtomicU32::new(store.pending());
        Self {
            store: Mutex::new(store),
            waiting,
        }
    }

    fn with_lock<T>(&self, f: impl FnOnce(&mut Store) -> T) -> T {
        let mut store = self.store.lock();
        let out = f(&mut store);
        self.waiting.store(store.pending(), Ordering::Release);
        out
    }

    fn try_sweep(&self, now: i64) {
        if let Some(mut store) = self.store.try_lock() {
            let _ = store.sweep(now);
            self.waiting.store(store.pending(), Ordering::Release);
        }
    }

    fn pending(&self) -> u32 {
        self.waiting.load(Ordering::Acquire)
    }
}

pub(super) struct Worker {
    tx: mpsc::Sender<(Uuid, Control)>,
    task: tokio::task::JoinHandle<()>,
    staging: Arc<Staging>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Worker {
    pub(super) fn start(store: Store, client: Client, state: Arc<Mutex<MeshRuntimeView>>) -> Self {
        let staging = Arc::new(Staging::new(store));
        let (tx, mut rx) = mpsc::channel::<(Uuid, Control)>(8);
        let storage = staging.clone();
        let task = tokio::spawn(async move {
            let mut active: Option<Stream> = None;
            let mut timer = tokio::time::interval(Duration::from_secs(1));
            let mut last_sweep = std::time::Instant::now();
            let mut used = std::collections::HashSet::new();
            loop {
                let (id, command) = tokio::select! {
                    _ = timer.tick() => {
                        if active.as_ref().is_some_and(|s| s.upload.expired() || s.reader.is_finished()) {
                            active = None;
                        }
                        if last_sweep.elapsed() >= Duration::from_secs(60) {
                            let storage = storage.clone();
                            tokio::task::spawn_blocking(move || {
                                storage.try_sweep(crate::util::now_unix());
                            });
                            last_sweep = std::time::Instant::now();
                        }
                        continue;
                    }
                    request = rx.recv() => match request { Some(request) => request, None => break },
                };
                let eligible = |target: &str| {
                    let view = state.lock();
                    view.phase == MeshPhase::Connected
                        && view.error.is_none()
                        && view
                            .peers
                            .iter()
                            .any(|p| p.id == target && p.online && p.can_receive_files)
                };
                let result = match command {
                    Control::Begin {
                        target,
                        manifest,
                        approval,
                    } => {
                        if active.is_some()
                            || !eligible(&target)
                            || used.len() >= 1024
                            || !used.insert(manifest.batch)
                        {
                            Err(failed())
                        } else {
                            Upload::begin(manifest, approval).and_then(|upload| {
                                active = Some(Stream::open(&client, target, upload)?);
                                Ok(Reply::Ok)
                            })
                        }
                    }
                    Control::Cancel { batch }
                        if active.as_ref().is_some_and(|s| s.upload.batch == batch) =>
                    {
                        active = None;
                        Ok(Reply::Ok)
                    }
                    Control::Push { .. } | Control::Seal { .. } | Control::Acknowledge { .. } => {
                        let Some(mut stream) = active.take() else {
                            Response::publish(id, Err(failed()));
                            continue;
                        };
                        if !eligible(&stream.target) {
                            Err(failed())
                        } else {
                            match tokio::time::timeout(Duration::from_secs(8), stream.step(command))
                                .await
                            {
                                Ok(Ok((reply, finished))) => {
                                    if !finished {
                                        active = Some(stream);
                                    }
                                    Ok(reply)
                                }
                                _ => Err(failed()),
                            }
                        }
                    }
                    Control::Cancel { .. } => Err(failed()),
                    command => {
                        let storage = storage.clone();
                        tokio::task::spawn_blocking(move || {
                            let result = storage
                                .with_lock(|store| store.process(command, crate::util::now_unix()));
                            Response::publish(id, result);
                        });
                        continue;
                    }
                };
                Response::publish(id, result);
            }
        });
        Self { tx, task, staging }
    }
    pub(super) fn command(&self, id: Uuid, command: Control) {
        if self.tx.try_send((id, command)).is_err() {
            Response::publish(id, Err(failed()));
        }
    }
    pub(super) async fn observe(
        staging: Arc<Staging>,
        client: &Client,
        update: TaildropInboxProto,
    ) {
        if update.endpoint_tag != "mesh-ts" {
            return;
        }
        let cancelled = tokio::task::spawn_blocking(move || {
            staging.with_lock(|store| {
                let now = crate::util::now_unix();
                for f in update.files {
                    if let Ok(size) = u64::try_from(f.size) {
                        let _ = store.register(&f.name, size, now);
                    }
                }
                let mut bytes = 0u64;
                update
                    .receiving
                    .into_iter()
                    .filter_map(|r| {
                        bytes = bytes.saturating_add(r.size.max(r.received_bytes).max(0) as u64);
                        (!store.fits(bytes)).then_some((r.sender_id, r.name))
                    })
                    .collect::<Vec<_>>()
            })
        })
        .await
        .unwrap_or_default();
        for (sender, name) in cancelled {
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                client.cancel_taildrop_receiving(sender, name),
            )
            .await;
        }
    }
    pub(super) fn store(&self) -> Arc<Staging> {
        self.staging.clone()
    }
    pub(super) fn pending(&self) -> Option<u32> {
        Some(self.staging.pending())
    }
}
fn failed() -> Error {
    Error::other("受控文件传输已中止，请重新发起")
}
struct Stream {
    upload: Upload,
    target: String,
    tx: Option<mpsc::Sender<TaildropSendClientMessage>>,
    reader: tokio::task::JoinHandle<Result<()>>,
}
impl Drop for Stream {
    fn drop(&mut self) {
        self.reader.abort();
    }
}
impl Stream {
    fn open(client: &Client, target: String, upload: Upload) -> Result<Self> {
        let (tx, rx) = mpsc::channel(8);
        let files = upload
            .entries()
            .map(|(name, size)| TaildropOutgoingFile { name, size })
            .collect();
        let start = TaildropSendStart {
            endpoint_tag: "mesh-ts".into(),
            peer_stable_id: target.clone(),
            files,
        };
        tx.try_send(TaildropSendClientMessage {
            message: Some(TaildropSendClientBody::Start(start)),
        })
        .map_err(|_| failed())?;
        let client = client.clone();
        let reader = tokio::spawn(async move {
            let mut response = client.send_taildrop_files(rx).await.map_err(|_| failed())?;
            while response.message().await.map_err(|_| failed())?.is_some() {}
            Ok(())
        });
        Ok(Self {
            upload,
            target,
            tx: Some(tx),
            reader,
        })
    }
    async fn send(&self, body: TaildropSendClientBody) -> Result<()> {
        self.tx
            .as_ref()
            .ok_or_else(failed)?
            .send(TaildropSendClientMessage {
                message: Some(body),
            })
            .await
            .map_err(|_| failed())
    }
    async fn step(&mut self, command: Control) -> Result<(Reply, bool)> {
        match command {
            Control::Push {
                batch,
                index,
                offset,
                data,
            } => {
                let bytes = self.upload.push(batch, index, offset, &data)?;
                for chunk in bytes.chunks(16 * 1024 - 64) {
                    self.send(TaildropSendClientBody::Chunk(TaildropFileChunk {
                        data: chunk.to_vec(),
                    }))
                    .await?;
                }
            }
            Control::Seal { batch, index } => {
                return Ok((Reply::Digest(self.upload.seal(batch, index)?), false));
            }
            Control::Acknowledge { event } => {
                let complete = self.upload.acknowledge(&event)?;
                self.send(TaildropSendClientBody::FileDone(TaildropFileDone {}))
                    .await?;
                if complete {
                    self.tx.take();
                    (&mut self.reader).await.map_err(|_| failed())??;
                    return Ok((Reply::Ok, true));
                }
            }
            _ => return Err(failed()),
        }
        Ok((Reply::Ok, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::inbox::{Approval, Entry, Manifest};
    #[tokio::test]
    async fn grpc_file_done_requires_exact_private_acknowledgement() {
        let request = Uuid::new_v4();
        let batch = Uuid::new_v4();
        let manifest = Manifest {
            request,
            batch,
            entries: vec![Entry {
                name: "display.bin".into(),
                size: 3,
            }],
        };
        let approval = Approval {
            request,
            batch,
            names: vec![Uuid::new_v4()],
        };
        let upload = Upload::begin(manifest, approval).unwrap();
        let name = upload.entries().next().unwrap().0;
        assert_ne!(name, "display.bin");
        let (tx, mut rx) = mpsc::channel(4);
        let mut stream = Stream {
            upload,
            target: "fixture".into(),
            tx: Some(tx),
            reader: tokio::spawn(async { Ok(()) }),
        };
        stream
            .step(Control::Push {
                batch,
                index: 0,
                offset: 0,
                data: "YWJj".into(),
            })
            .await
            .unwrap();
        let Some(TaildropSendClientBody::Chunk(chunk)) = rx.recv().await.unwrap().message else {
            panic!()
        };
        assert_eq!(chunk.data, b"abc");
        let (Reply::Digest(event), false) = stream
            .step(Control::Seal { batch, index: 0 })
            .await
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(event.name, name);
        assert!(rx.try_recv().is_err());
        let mut forged = event.clone();
        forged.bytes = 4;
        assert!(
            stream
                .step(Control::Acknowledge { event: forged })
                .await
                .is_err()
        );
        assert!(rx.try_recv().is_err());
        assert!(matches!(
            stream.step(Control::Acknowledge { event }).await,
            Ok((Reply::Ok, true))
        ));
        assert!(matches!(
            rx.recv().await.unwrap().message,
            Some(TaildropSendClientBody::FileDone(_))
        ));
    }

    #[test]
    fn staging_waits_for_concurrent_lock_and_keeps_pending_count_stable() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), 100).unwrap();
        std::fs::write(store.incoming().join("sample.txt"), b"hello").unwrap();
        let staging = Arc::new(Staging::new(store));
        assert_eq!(staging.pending(), 0);
        staging.with_lock(|s| {
            s.register("sample.txt", 5, 100).unwrap();
        });
        assert_eq!(staging.pending(), 1);

        let guard = staging.store.lock();
        // Snapshot polling while observe() hashes a file never drops the count to None/0.
        assert_eq!(staging.pending(), 1);
        let worker_ref = staging.clone();
        let reader = std::thread::spawn(move || {
            worker_ref.with_lock(|s| s.process(Control::List, 100).unwrap())
        });
        std::thread::sleep(Duration::from_millis(20));
        drop(guard);
        let Reply::Entries(items) = reader.join().unwrap() else {
            panic!("expected staged item list");
        };
        assert_eq!(items.len(), 1);
        assert_eq!(staging.pending(), 1);
    }
}
