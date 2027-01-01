//! Local, bounded audit of decisions. No free-form or peer-supplied data.
use super::*;
use std::collections::VecDeque;
use std::path::Path;
use tokio::sync::mpsc;

const RETAIN: i64 = 7 * 24 * 3600;
const LIMIT: usize = 512;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Action {
    Pair,
    Publish,
    Read,
    Receive,
    Files,
    Revoke,
    Deny,
    Reset,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Decision {
    Approved,
    Refused,
    Expired,
    Completed,
    Failed,
    Remembered,
}

#[derive(Serialize, Deserialize)]
struct Event {
    at: i64,
    operation: u64,
    action: Action,
    outcome: Decision,
}

#[derive(Default)]
pub(super) struct Audit {
    tx: std::sync::OnceLock<mpsc::Sender<Option<Event>>>,
}

fn persist(path: &Path, events: Vec<Option<Event>>) -> Result<()> {
    let now = crate::util::now_unix();
    let mut items: VecDeque<Event> = std::fs::metadata(path)
        .ok()
        .filter(|m| m.len() <= 256 * 1024)
        .and_then(|_| std::fs::read(path).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    items.retain(|e| (now - RETAIN..=now).contains(&e.at));
    for event in events {
        match event {
            Some(item) => items.push_front(item),
            None => items.clear(),
        }
    }
    items.truncate(LIMIT);
    crate::util::atomic_write_private(path, &serde_json::to_vec(&items)?)
}

impl AppService {
    fn enqueue_audit(&self, event: Option<Event>) {
        let sender = self.inner.mesh.trust().audit.tx.get_or_init(|| {
            let (tx, mut rx) = mpsc::channel(128);
            let paths = self.inner.paths.clone();
            self.spawn(async move {
                while let Some(first) = rx.recv().await {
                    let mut batch = vec![first];
                    while let Ok(e) = rx.try_recv() {
                        batch.push(e);
                    }
                    let home = paths.clone();
                    let _ = tokio::task::spawn_blocking(move || -> Result<()> {
                        let _writer = crate::mcp::owner::DirectoryWriteLock::acquire(&home)?;
                        persist(&home.data_dir.join("mesh-trust-audit.json"), batch)
                    })
                    .await;
                }
            });
            tx
        });
        if sender.try_send(event).is_err() {
            self.toast(ToastLevel::Warning, "授权记录队列已满，请稍后重试");
        }
    }

    pub(super) fn trust_event(&self, action: Action, outcome: Decision) {
        self.enqueue_audit(Some(Event {
            at: crate::util::now_unix(),
            operation: uuid::Uuid::new_v4().as_u128() as u64,
            action,
            outcome,
        }));
    }

    pub fn clear_mesh_trust_audit(&self) {
        self.enqueue_audit(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn audit_is_bounded_and_can_be_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit");
        let values = (0..(LIMIT + 4))
            .map(|i| {
                Some(Event {
                    at: crate::util::now_unix(),
                    operation: i as u64,
                    action: Action::Read,
                    outcome: Decision::Approved,
                })
            })
            .collect();
        persist(&path, values).unwrap();
        let items: Vec<Event> = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(items.len(), LIMIT);
        persist(&path, vec![None]).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"[]");
    }
}
