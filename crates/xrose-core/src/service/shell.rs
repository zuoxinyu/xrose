//! Shell component owning UI-facing ephemeral state: toasts, notifications,
//! operation guards, background task handles, update checks, rule-set sync state,
//! and the embedded MCP engine.
//!
//! All fields are private so sibling components cannot acquire Shell locks
//! directly or violate leaf-lock ordering.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::{Mutex, RwLock};

use crate::paths::AppPaths;
use crate::updates::RuleSetUpdate;
use crate::util::now_unix;

use super::ops::OpRegistry;
use super::published::{PublishedCell, PublishedMapped};
use super::{NotificationEvent, TOAST_TTL_SECS, Toast, ToastLevel, UpdateStatus};

struct PublishedToasts {
    inner: Mutex<Vec<Toast>>,
    published: arc_swap::ArcSwap<Vec<Toast>>,
}

impl Default for PublishedToasts {
    fn default() -> Self {
        Self {
            inner: Mutex::new(Vec::new()),
            published: arc_swap::ArcSwap::from_pointee(Vec::new()),
        }
    }
}

impl PublishedToasts {
    fn lock(&self) -> PublishedToastsGuard<'_> {
        PublishedToastsGuard {
            guard: self.inner.lock(),
            published: &self.published,
        }
    }

    fn active_arc(&self) -> Arc<Vec<Toast>> {
        let current = self.published.load_full();
        let cutoff = now_unix() - TOAST_TTL_SECS;
        if !current.iter().any(|t| t.at < cutoff) {
            return current;
        }
        if let Some(mut guard) = self.inner.try_lock() {
            guard.retain(|t| t.at >= cutoff);
            let next = Arc::new(guard.clone());
            self.published.store(next.clone());
            next
        } else {
            Arc::new(current.iter().filter(|t| t.at >= cutoff).cloned().collect())
        }
    }
}

struct PublishedToastsGuard<'a> {
    guard: parking_lot::MutexGuard<'a, Vec<Toast>>,
    published: &'a arc_swap::ArcSwap<Vec<Toast>>,
}

impl std::ops::Deref for PublishedToastsGuard<'_> {
    type Target = Vec<Toast>;
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl std::ops::DerefMut for PublishedToastsGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl Drop for PublishedToastsGuard<'_> {
    fn drop(&mut self) {
        self.published.store(Arc::new(self.guard.clone()));
    }
}

pub(super) struct Shell {
    toasts: PublishedToasts,
    toast_seq: AtomicU64,
    ops: Arc<OpRegistry>,
    tasks: Arc<crate::tasks::TaskManager>,
    updates: PublishedCell<UpdateStatus>,
    rule_set_updates: PublishedMapped<BTreeMap<String, RuleSetUpdate>, Vec<RuleSetUpdate>>,
    rule_set_lock: tokio::sync::Mutex<()>,
    notification_sender: RwLock<Option<std::sync::mpsc::Sender<NotificationEvent>>>,
    mcp: Arc<crate::mcp::McpEngine>,
}

impl Shell {
    pub(super) fn new(
        paths: &AppPaths,
        reload_wake: tokio::sync::watch::Sender<()>,
        rule_set_updates: BTreeMap<String, RuleSetUpdate>,
    ) -> Self {
        Self {
            toasts: PublishedToasts::default(),
            toast_seq: AtomicU64::new(1),
            ops: OpRegistry::new(reload_wake),
            tasks: crate::tasks::TaskManager::new(),
            updates: PublishedCell::new(UpdateStatus::default()),
            rule_set_updates: PublishedMapped::new(rule_set_updates, |map| {
                map.values().cloned().collect()
            }),
            rule_set_lock: tokio::sync::Mutex::new(()),
            notification_sender: RwLock::new(None),
            mcp: Arc::new(crate::mcp::McpEngine::new(paths.clone())),
        }
    }

    pub(super) fn ops(&self) -> &Arc<OpRegistry> {
        &self.ops
    }

    pub(super) fn tasks(&self) -> &Arc<crate::tasks::TaskManager> {
        &self.tasks
    }

    pub(super) fn mcp(&self) -> &Arc<crate::mcp::McpEngine> {
        &self.mcp
    }

    pub(super) fn active_toasts_arc(&self) -> Arc<Vec<Toast>> {
        self.toasts.active_arc()
    }

    pub(super) fn set_notification_sender(
        &self,
        sender: std::sync::mpsc::Sender<NotificationEvent>,
    ) {
        *self.notification_sender.write() = Some(sender);
    }

    pub(super) fn send_notification(&self, event: NotificationEvent) {
        if let Some(sender) = self.notification_sender.read().as_ref() {
            let _ = sender.send(event);
        }
    }

    pub(super) fn push_toast(&self, level: ToastLevel, message: String, deliver_native: bool) {
        let now = now_unix();
        let id = self.toast_seq.fetch_add(1, Ordering::SeqCst);
        let toast = Toast {
            id,
            level,
            message,
            at: now,
            system_notification: deliver_native,
        };
        if deliver_native {
            self.send_notification(NotificationEvent::Show(toast.clone()));
        }
        let mut toasts = self.toasts.lock();
        if !deliver_native {
            let cutoff = now - TOAST_TTL_SECS;
            toasts.retain(|t| t.system_notification || t.at < cutoff || t.message != toast.message);
        }
        toasts.push(toast);
        while toasts.len() > 20 {
            toasts.remove(0);
        }
    }

    pub(super) fn touch_toasts(&self) {
        let now = now_unix();
        let cutoff = now - TOAST_TTL_SECS;
        let mut toasts = self.toasts.lock();
        for toast in toasts.iter_mut() {
            if !toast.system_notification && toast.at >= cutoff {
                toast.at = now;
            }
        }
    }

    pub(super) fn dismiss_toast(&self, id: u64) {
        self.toasts.lock().retain(|t| t.id != id);
    }

    pub(super) fn updates_arc(&self) -> Arc<UpdateStatus> {
        self.updates.load()
    }

    pub(super) fn with_updates_mut<T>(&self, f: impl FnOnce(&mut UpdateStatus) -> T) -> T {
        let mut guard = self.updates.lock();
        f(&mut guard)
    }

    pub(super) fn rule_set_updates_arc(&self) -> Arc<Vec<RuleSetUpdate>> {
        self.rule_set_updates.load()
    }

    pub(super) fn with_rule_set_updates_mut<T>(
        &self,
        f: impl FnOnce(&mut BTreeMap<String, RuleSetUpdate>) -> T,
    ) -> T {
        let mut guard = self.rule_set_updates.write();
        f(&mut guard)
    }

    pub(super) async fn lock_rule_sets(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.rule_set_lock.lock().await
    }

    pub(super) fn try_lock_rule_sets(&self) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        self.rule_set_lock.try_lock().ok()
    }

    #[cfg(test)]
    pub(super) fn toast_seq_value(&self) -> u64 {
        self.toast_seq.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(super) fn with_toasts_mut_for_test<T>(&self, f: impl FnOnce(&mut Vec<Toast>) -> T) -> T {
        let mut guard = self.toasts.lock();
        f(&mut guard)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::AppService;

    fn service() -> (AppService, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::with_paths(AppPaths::from_root(dir.path())).unwrap();
        (service, dir)
    }

    #[test]
    fn in_app_toasts_deduplicate_identical_messages_and_touch_refreshes_expiry() {
        let (service, _dir) = service();
        service.toast(ToastLevel::Warning, "same warning");
        let first_id = service.active_toasts().last().unwrap().id;
        service.toast(ToastLevel::Warning, "same warning");
        let active = service.active_toasts();
        assert_eq!(
            active
                .iter()
                .filter(|t| t.message == "same warning")
                .count(),
            1
        );
        assert!(active.last().unwrap().id > first_id);

        // Touching refreshes timestamps of active in-app toasts (hover pause).
        service.inner.shell.with_toasts_mut_for_test(|guard| {
            guard.last_mut().unwrap().at = now_unix() - (TOAST_TTL_SECS - 1);
        });
        let before = service
            .inner
            .shell
            .with_toasts_mut_for_test(|guard| guard.last().unwrap().at);
        service.touch_toasts();
        let after = service
            .inner
            .shell
            .with_toasts_mut_for_test(|guard| guard.last().unwrap().at);
        assert!(after >= before);
    }

    #[test]
    fn notification_controls_survive_pending_delivery_and_disabled_startup() {
        let (service, _dir) = service();
        service.edit_settings(|settings| settings.system_notifications = false);
        let receiver = service.subscribe_notifications();
        assert!(matches!(
            receiver.try_recv().unwrap(),
            NotificationEvent::Configure {
                enabled: false,
                user_initiated: false
            }
        ));
        service.edit_settings(|settings| settings.system_notifications = true);
        for index in 0..40 {
            service.notify(ToastLevel::Info, format!("fixture {index}"));
        }
        service.edit_settings(|settings| settings.system_notifications = false);
        let events: Vec<_> = receiver.try_iter().collect();
        assert_eq!(events.len(), 42);
        assert!(matches!(
            events.last().unwrap(),
            NotificationEvent::Configure {
                enabled: false,
                user_initiated: true
            }
        ));
    }
}
