//! Local owner for paired mesh actions. Only sanitized view types leave this module.
mod audit;
use audit::{Action, Decision};
mod config;
mod files;
pub(super) use config::approved_selection;
mod protocol;
mod state;

use super::{AppService, OpKind, ToastLevel};
use crate::{
    Error, Result,
    mesh::{MeshProvider, sync::data::ShareRow},
};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
pub(super) use state::State;
use state::{Contact, Session, denied, unavailable};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::Ordering,
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

const WAIT: Duration = Duration::from_secs(120);
const MAX_PENDING: usize = 16;
const MAX_PER_DEVICE: usize = 3;

#[derive(Clone, Debug, Default)]
pub struct TrustView {
    pub error: Option<String>,
    pub windows: BTreeMap<String, u64>,
    pub devices: Vec<DeviceView>,
    pub pending: Vec<PendingView>,
}

#[derive(Clone, Debug, Default)]
pub struct DeviceView {
    pub id: String,
    pub profile: String,
    pub peer: String,
    pub locator: Vec<String>,
    pub name: String,
    pub blocked: bool,
    pub deny_config: bool,
    pub file_grant: bool,
    pub file_limits: Option<(usize, u64)>,
    pub confirmed: bool,
    pub grants: Vec<PublicationView>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PublicationView {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug)]
pub struct PendingView {
    pub id: String,
    pub profile: String,
    pub name: String,
    pub remaining: u64,
    pub kind: RequestKind,
}

#[derive(Clone, Debug)]
pub enum RequestKind {
    Pair {
        verification: String,
    },
    Config {
        rows: Vec<ShareRow>,
        publish_only: bool,
        source_label: String,
    },
    Choose {
        offers: Vec<PublicationView>,
    },
    Files {
        entries: Vec<(String, u64)>,
        manual: bool,
    },
}

struct Answer {
    keys: BTreeSet<String>,
    remember: bool,
}

struct Pending {
    view: PendingView,
    device: String,
    generation: Option<u64>,
    expiry: Instant,
    reply: oneshot::Sender<Answer>,
}

struct Rejection {
    streak: u32,
    last_at: Instant,
    until: Option<Instant>,
}

#[derive(Default)]
struct Queue {
    windows: BTreeMap<String, (u64, Instant)>,
    pairing: BTreeSet<String>,
    requests: BTreeMap<(String, String), Instant>,
    active: BTreeSet<(String, String)>,
    pending: BTreeMap<String, Pending>,
    rejections: BTreeMap<String, Rejection>,
}

impl Queue {
    fn window(&self, profile: &str, generation: u64, now: Instant) -> Option<Instant> {
        self.windows
            .get(profile)
            .and_then(|&(g, t)| (g == generation && t > now).then_some(t))
    }

    fn cancel(&mut self, profile: &str) {
        self.windows.remove(profile);
        self.pending.retain(|_, p| p.view.profile != profile);
    }

    fn record_decision(&mut self, device: &str, kind: &RequestKind, allow: bool, now: Instant) {
        if !matches!(
            kind,
            RequestKind::Config {
                publish_only: false,
                ..
            } | RequestKind::Files { manual: false, .. }
        ) {
            return;
        }
        self.rejections
            .retain(|_, r| now.saturating_duration_since(r.last_at) <= WAIT);
        if allow {
            self.rejections.remove(device);
            return;
        }
        let entry = self
            .rejections
            .entry(device.to_owned())
            .or_insert(Rejection {
                streak: 0,
                last_at: now,
                until: None,
            });
        entry.streak = entry.streak.saturating_add(1);
        entry.last_at = now;
        if entry.streak >= 2 {
            let secs = match entry.streak {
                2 => 10,
                3 => 30,
                _ => 60,
            };
            entry.until = Some(now + Duration::from_secs(secs));
        }
    }

    fn reserve(&mut self, pending: Pending, now: Instant) -> Result<()> {
        self.rejections
            .retain(|_, r| now.saturating_duration_since(r.last_at) <= WAIT);
        self.pending
            .retain(|_, p| p.expiry > now && !p.reply.is_closed());
        if !matches!(pending.view.kind, RequestKind::Pair { .. }) {
            let mut per_device = 0;
            let mut total = 0;
            for other in self.pending.values() {
                if !matches!(other.view.kind, RequestKind::Pair { .. }) {
                    total += 1;
                    if pending.device == other.device {
                        per_device += 1;
                    }
                }
            }
            let throttled = self
                .rejections
                .get(&pending.device)
                .and_then(|r| r.until)
                .is_some_and(|until| until > now);
            if total >= MAX_PENDING || per_device >= MAX_PER_DEVICE || throttled {
                return Err(Error::other("待确认请求过多，请稍后再试"));
            }
        }
        self.pending.insert(pending.view.id.clone(), pending);
        Ok(())
    }
}

// Dropping an async operation (including an outer timeout) must retire its prompt.
struct Prompt<'a>(&'a Mutex<Queue>, String);
impl Drop for Prompt<'_> {
    fn drop(&mut self) {
        self.0.lock().pending.remove(&self.1);
    }
}

fn safe_name(s: &str) -> String {
    s.chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
        .take(80)
        .collect()
}

impl AppService {
    pub(super) fn trust_view(&self) -> TrustView {
        let state = &self.inner.mesh.trust();
        let mesh = self.inner.mesh.controller().snapshot();
        let mut view = state.devices_for_mesh(&mesh);
        let now = Instant::now();
        let q = state.queue.lock();
        for (profile, (_, t)) in &q.windows {
            if *t > now {
                view.windows
                    .insert(profile.clone(), (*t - now).as_secs() + 1);
            }
        }
        for p in q
            .pending
            .values()
            .filter(|p| p.expiry > now && !p.reply.is_closed())
        {
            let mut item = p.view.clone();
            item.remaining = (p.expiry - now).as_secs() + 1;
            view.pending.push(item);
        }
        view.pending.sort_by_key(|p| p.remaining);
        view
    }

    async fn prompt(
        &self,
        profile: &str,
        generation: Option<u64>,
        device: &str,
        name: &str,
        kind: RequestKind,
        expiry: Instant,
    ) -> Result<Answer> {
        if expiry <= Instant::now() || self.inner.shutting_down.load(Ordering::Acquire) {
            return Err(denied());
        }
        let id = crate::util::new_id("ask");
        let action = match kind {
            RequestKind::Pair { .. } => Action::Pair,
            RequestKind::Config { .. } => Action::Publish,
            RequestKind::Choose { .. } => Action::Receive,
            RequestKind::Files { .. } => Action::Files,
        };
        let (tx, rx) = oneshot::channel();
        let queue = &self.inner.mesh.trust().queue;
        let view = PendingView {
            id: id.clone(),
            profile: profile.to_owned(),
            name: safe_name(name),
            remaining: 0,
            kind,
        };
        queue.lock().reserve(
            Pending {
                view,
                device: device.to_owned(),
                generation,
                expiry,
                reply: tx,
            },
            Instant::now(),
        )?;
        let _cleanup = Prompt(queue, id);
        self.publish_mesh_view();
        self.notify(ToastLevel::Info, "有新的组网请求，请在后台任务中确认");
        let reply = tokio::time::timeout_at(expiry.into(), rx).await;
        drop(_cleanup);
        self.publish_mesh_view();
        self.trust_event(
            action,
            match &reply {
                Ok(Ok(_)) => Decision::Approved,
                Ok(Err(_)) => Decision::Refused,
                Err(_) => Decision::Expired,
            },
        );
        reply
            .map_err(|_| Error::other("确认已超时，请重新发起请求"))?
            .map_err(|_| denied())
    }

    pub fn answer_mesh_trust(&self, id: &str, allow: bool, keys: BTreeSet<String>, remember: bool) {
        let item = self.inner.mesh.trust().queue.lock().pending.remove(id);
        let Some(p) = item else { return };
        let now = Instant::now();
        if !allow {
            self.inner.mesh.trust().queue.lock().record_decision(
                &p.device,
                &p.view.kind,
                false,
                now,
            );
            self.publish_mesh_view();
            return;
        }
        let live = p.generation.is_none_or(|g| {
            self.inner
                .mesh
                .controller()
                .trust_session(&p.view.profile)
                .is_some_and(|s| s.0 == g)
        });
        if !live || p.expiry <= now || self.inner.shutting_down.load(Ordering::Acquire) {
            self.publish_mesh_view();
            self.toast(ToastLevel::Warning, "请求已失效，请重新发起");
            return;
        }
        self.inner
            .mesh
            .trust()
            .queue
            .lock()
            .record_decision(&p.device, &p.view.kind, true, now);
        self.publish_mesh_view();
        let _ = p.reply.send(Answer { keys, remember });
    }

    pub fn set_mesh_pairing_window(&self, profile: &str, open: bool) {
        let state = &self.inner.mesh.trust();
        if !open {
            let mut queue = state.queue.lock();
            queue.windows.remove(profile);
            queue.pending.retain(|_, p| {
                p.view.profile != profile || !matches!(p.view.kind, RequestKind::Pair { .. })
            });
            drop(queue);
            self.publish_mesh_view();
        } else if let Ok(session) = self.trust_context(profile, None) {
            if state.devices().error.is_some() {
                self.toast(ToastLevel::Error, unavailable().to_string());
                return;
            }
            state.queue.lock().windows.insert(
                profile.to_owned(),
                (session.generation, Instant::now() + WAIT),
            );
            self.publish_mesh_view();
        } else {
            self.toast(ToastLevel::Warning, "请先连接网络并等待设备身份就绪");
        }
    }

    pub fn set_mesh_config_denied(&self, device_id: &str, denied: bool) {
        let id = device_id.to_owned();
        self.trust_task(OpKind::MeshPermissions, move |service| async move {
            service
                .trust_blocking(move |s| s.configure_access(&id, denied))
                .await?;
            service.trust_event(Action::Deny, Decision::Completed);
            Ok(())
        });
    }

    pub fn revoke_mesh_file_grant(&self, id: &str) {
        let id = id.to_owned();
        self.trust_task(OpKind::MeshPermissions, move |s| async move {
            s.trust_blocking(move |service| service.clear_file_grant(&id))
                .await?;
            s.trust_event(Action::Revoke, Decision::Completed);
            Ok(())
        });
    }

    pub fn forget_mesh_device(&self, device_id: &str, block: bool) {
        let id = device_id.to_owned();
        self.trust_task(OpKind::MeshPermissions, move |service| async move {
            service
                .trust_blocking(move |s| s.remove_trust(&id, block, None))
                .await?;
            service.trust_event(Action::Revoke, Decision::Completed);
            Ok(())
        });
    }

    pub fn revoke_mesh_publication(&self, device_id: &str, grant_id: &str) {
        let (id, grant) = (device_id.to_owned(), grant_id.to_owned());
        self.trust_task(OpKind::MeshPermissions, move |service| async move {
            service
                .trust_blocking(move |s| s.remove_trust(&id, false, Some(&grant)))
                .await?;
            service.trust_event(Action::Revoke, Decision::Completed);
            Ok(())
        });
    }

    pub fn reset_mesh_trust(&self) {
        self.trust_task(OpKind::MeshPermissions, move |service| async move {
            service.trust_blocking(|s| s.reset_trust_store()).await?;
            service.trust_event(Action::Reset, Decision::Completed);
            Ok(())
        });
    }

    fn trust_task<F: Future<Output = Result<()>> + Send + 'static>(
        &self,
        op_kind: OpKind,
        run: impl FnOnce(Self) -> F + Send + 'static,
    ) {
        let Some(op) = self.inner.shell.ops().try_acquire_one(op_kind) else {
            return;
        };
        let service = self.clone();
        self.spawn(async move {
            let result = run(service.clone()).await;
            service.publish_mesh_view();
            drop(op);
            if let Err(err) = result {
                service.toast(ToastLevel::Error, err.to_string());
            }
        });
    }

    async fn trust_blocking<T: Send + 'static>(
        &self,
        run: impl FnOnce(&Self) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let service = self.clone();
        tokio::task::spawn_blocking(move || run(&service))
            .await
            .map_err(|_| unavailable())?
    }
}
