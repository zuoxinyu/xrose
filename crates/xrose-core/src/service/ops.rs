//! Typed operation guards replacing ad-hoc string `busy` keys.
//!
//! `OpRegistry` tracks both exclusive operations (guarded by RAII [`OpGuard`])
//! and overlapping coalesced operations (guarded by [`SharedOpGuard`]),
//! publishing an immutable [`OpSet`] snapshot via `ArcSwap` so `UiSnapshot`
//! reads remain lock-free.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use arc_swap::ArcSwap;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::model::CoreKind;

/// Typed identifier for every background/foreground operation reflected in
/// `UiSnapshot::busy` and mutual-exclusion gates.
///
/// Variant ordering places `Mesh` before `MeshExit` before `Core` so canonical
/// multi-key acquisition always orders mesh before core.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpKind {
    Mesh,
    MeshExit,
    Core,
    Helper,
    Power,
    ExitPolicy,
    MeshForward,
    MeshSsh,
    MeshDesktop,
    MeshShare,
    MeshSync,
    MeshPermissions,
    MeshFileSend,
    MeshFileReview,
    MeshPair(String),
    MeshPublish(String),
    TailRemote,
    Proxy,
    Install,
    Validate,
    Autostart,
    Doctor,
    RuleSets,
    RecordingExport,
    FirewallRule,
    FailedRule,
    ConnectionsRefresh,
    ConnectionClose,
    Stun,
    NetworkReport,
    DnsProbe,
    RouteFile,
    ConfigImport,
    NodeLocations,
    TrafficSetting,
    TrafficQuery,
    TrafficClear,
    UpdatesApp,
    UpdatesCore(CoreKind),
    Subscription(String),
    VpnAuth(String),
    AutoProbe,
    Latency,
    LatencyTarget(String),
    Download,
    DownloadTarget(String),
    Reachability,
    ReachabilityTarget(String),
}

impl OpKind {
    /// Operations that share the probe mutual-exclusion group.
    pub const PROBE_GROUP: &'static [OpKind] = &[
        OpKind::Latency,
        OpKind::Download,
        OpKind::Reachability,
        OpKind::AutoProbe,
    ];

    /// Whether holding this operation authorizes `CoreManager` lifecycle calls.
    pub fn is_core_admission(&self) -> bool {
        matches!(
            self,
            OpKind::Core | OpKind::Helper | OpKind::ExitPolicy | OpKind::Mesh
        )
    }

    fn wakes_reload(&self) -> bool {
        matches!(self, OpKind::Core | OpKind::Helper)
    }
}

/// Immutable set of active operations exposed in [`super::UiSnapshot`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpSet(BTreeSet<OpKind>);

impl OpSet {
    pub fn new(ops: BTreeSet<OpKind>) -> Self {
        Self(ops)
    }

    pub fn contains(&self, kind: &OpKind) -> bool {
        self.0.contains(kind)
    }

    pub fn any_of(&self, kinds: &[OpKind]) -> bool {
        kinds.iter().any(|k| self.0.contains(k))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn iter(&self) -> std::collections::btree_set::Iter<'_, OpKind> {
        self.0.iter()
    }

    pub fn is_probing(&self) -> bool {
        self.any_of(OpKind::PROBE_GROUP)
    }

    pub fn is_checking_updates(&self) -> bool {
        self.0
            .iter()
            .any(|k| matches!(k, OpKind::UpdatesApp | OpKind::UpdatesCore(_)))
    }

    pub fn is_mesh_trust_working(&self) -> bool {
        self.0.iter().any(|k| {
            matches!(
                k,
                OpKind::MeshSync
                    | OpKind::MeshFileReview
                    | OpKind::MeshFileSend
                    | OpKind::MeshPair(_)
                    | OpKind::MeshPublish(_)
            )
        })
    }

    pub fn has_subscription(&self, id: &str) -> bool {
        self.0
            .iter()
            .any(|k| matches!(k, OpKind::Subscription(s) if s == id))
    }

    pub fn has_any_subscription(&self) -> bool {
        self.0.iter().any(|k| matches!(k, OpKind::Subscription(_)))
    }

    pub fn has_latency_target(&self, key: &str) -> bool {
        self.0
            .iter()
            .any(|k| matches!(k, OpKind::LatencyTarget(s) if s == key))
    }

    pub fn has_download_target(&self, key: &str) -> bool {
        self.0
            .iter()
            .any(|k| matches!(k, OpKind::DownloadTarget(s) if s == key))
    }

    pub fn has_reachability_target(&self, key: &str) -> bool {
        self.0
            .iter()
            .any(|k| matches!(k, OpKind::ReachabilityTarget(s) if s == key))
    }

    pub fn has_vpn_auth(&self, id: &str) -> bool {
        self.0
            .iter()
            .any(|k| matches!(k, OpKind::VpnAuth(s) if s == id))
    }

    pub fn has_mesh_pair(&self, profile: &str) -> bool {
        self.0
            .iter()
            .any(|k| matches!(k, OpKind::MeshPair(s) if s == profile))
    }

    pub fn has_mesh_publish(&self, id: &str) -> bool {
        self.0
            .iter()
            .any(|k| matches!(k, OpKind::MeshPublish(s) if s == id))
    }
}

#[derive(Default)]
struct OpTable {
    exclusive: BTreeSet<OpKind>,
    shared: BTreeMap<OpKind, usize>,
}

impl OpTable {
    fn is_active(&self, kind: &OpKind) -> bool {
        self.exclusive.contains(kind) || self.shared.contains_key(kind)
    }

    fn build_set(&self) -> OpSet {
        let mut combined = self.exclusive.clone();
        combined.extend(self.shared.keys().cloned());
        OpSet(combined)
    }
}

/// Process-local registry of active operations and admission gates.
pub struct OpRegistry {
    table: Mutex<OpTable>,
    published: ArcSwap<OpSet>,
    reload_wake: tokio::sync::watch::Sender<()>,
    notify: tokio::sync::Notify,
}

impl OpRegistry {
    pub fn new(reload_wake: tokio::sync::watch::Sender<()>) -> Arc<Self> {
        Arc::new(Self {
            table: Mutex::new(OpTable::default()),
            published: ArcSwap::from_pointee(OpSet::default()),
            reload_wake,
            notify: tokio::sync::Notify::new(),
        })
    }

    pub fn snapshot(&self) -> Arc<OpSet> {
        self.published.load_full()
    }

    pub fn contains(&self, kind: &OpKind) -> bool {
        self.published.load().contains(kind)
    }

    pub fn any_of(&self, kinds: &[OpKind]) -> bool {
        self.published.load().any_of(kinds)
    }

    pub fn has_subscription(&self, id: &str) -> bool {
        self.published.load().has_subscription(id)
    }

    fn publish_locked(&self, table: &OpTable) {
        self.published.store(Arc::new(table.build_set()));
    }

    /// Atomically checks that none of `acquire` or `blocked_by` are active,
    /// invokes `on_acquire` synchronously under the registry lock, and if it
    /// returns `Some(value)`, inserts all `acquire` keys and returns an RAII
    /// [`OpGuard`].
    pub fn try_acquire_if<T>(
        self: &Arc<Self>,
        acquire: &[OpKind],
        blocked_by: &[OpKind],
        on_acquire: impl FnOnce() -> Option<T>,
    ) -> Option<(OpGuard, T)> {
        let mut table = self.table.lock();
        if acquire.iter().any(|k| table.is_active(k))
            || blocked_by.iter().any(|k| table.is_active(k))
        {
            return None;
        }
        let value = on_acquire()?;
        let mut held: Vec<OpKind> = acquire.to_vec();
        held.sort();
        held.dedup();
        for kind in &held {
            table.exclusive.insert(kind.clone());
        }
        self.publish_locked(&table);
        drop(table);
        Some((
            OpGuard {
                registry: Arc::clone(self),
                held: Mutex::new(held),
            },
            value,
        ))
    }

    pub fn try_acquire(self: &Arc<Self>, acquire: &[OpKind]) -> Option<OpGuard> {
        self.try_acquire_if(acquire, &[], || Some(()))
            .map(|(g, _)| g)
    }

    pub fn try_acquire_one(self: &Arc<Self>, kind: OpKind) -> Option<OpGuard> {
        self.try_acquire(&[kind])
    }

    pub fn try_acquire_blocked(
        self: &Arc<Self>,
        acquire: &[OpKind],
        blocked_by: &[OpKind],
    ) -> Option<OpGuard> {
        self.try_acquire_if(acquire, blocked_by, || Some(()))
            .map(|(g, _)| g)
    }

    /// Acquires a probe operation atomically while excluding every operation
    /// in [`OpKind::PROBE_GROUP`] plus `extra_blockers`, optionally registering
    /// per-target subkeys up front.
    pub fn try_acquire_probe(
        self: &Arc<Self>,
        kind: OpKind,
        extra_blockers: &[OpKind],
        subkeys: impl IntoIterator<Item = OpKind>,
    ) -> Option<OpGuard> {
        let mut acquire = vec![kind];
        acquire.extend(subkeys);
        let mut blockers = OpKind::PROBE_GROUP.to_vec();
        blockers.extend_from_slice(extra_blockers);
        self.try_acquire_blocked(&acquire, &blockers)
    }

    /// Waits asynchronously until all requested operations can be acquired
    /// atomically. Keys are canonicalized in [`OpKind`] order (`Mesh` before
    /// `Core`).
    pub async fn acquire_async(self: &Arc<Self>, acquire: &[OpKind]) -> OpGuard {
        let mut sorted = acquire.to_vec();
        sorted.sort();
        sorted.dedup();
        loop {
            let notified = self.notify.notified();
            if let Some(guard) = self.try_acquire(&sorted) {
                return guard;
            }
            notified.await;
        }
    }

    /// Waits asynchronously until none of `kinds` are active.
    pub async fn wait_idle(&self, kinds: &[OpKind]) {
        loop {
            let notified = self.notify.notified();
            if !self.any_of(kinds) {
                return;
            }
            notified.await;
        }
    }

    /// Tracks an overlapping coalesced background task (such as `Doctor` or
    /// `TrafficQuery`). The operation remains active in `UiSnapshot::busy`
    /// until the last [`SharedOpGuard`] drops.
    pub fn track_shared(self: &Arc<Self>, kind: OpKind) -> SharedOpGuard {
        let mut table = self.table.lock();
        let count = table.shared.entry(kind.clone()).or_insert(0);
        *count += 1;
        if *count == 1 {
            self.publish_locked(&table);
        }
        drop(table);
        SharedOpGuard {
            registry: Arc::clone(self),
            kind,
        }
    }
}

/// RAII guard for one or more exclusive [`OpKind`] entries.
///
/// `'static + Send + Sync` so it can move into spawned async or blocking tasks.
pub struct OpGuard {
    registry: Arc<OpRegistry>,
    held: Mutex<Vec<OpKind>>,
}

impl OpGuard {
    /// Adds a per-target subkey to this guard (for sequential batch probes).
    pub fn add_subkey(&self, key: OpKind) {
        let mut held = self.held.lock();
        if held.contains(&key) {
            return;
        }
        let mut table = self.registry.table.lock();
        table.exclusive.insert(key.clone());
        self.registry.publish_locked(&table);
        drop(table);
        held.push(key);
    }

    /// Releases a single held key early while keeping the rest of the guard.
    pub fn release_key(&self, key: &OpKind) {
        let mut held = self.held.lock();
        let Some(pos) = held.iter().position(|k| k == key) else {
            return;
        };
        let removed = held.remove(pos);
        drop(held);
        let mut table = self.registry.table.lock();
        let changed = table.exclusive.remove(&removed);
        if changed {
            self.registry.publish_locked(&table);
        }
        drop(table);
        if changed {
            self.registry.notify.notify_waiters();
            if removed.wakes_reload() {
                let _ = self.registry.reload_wake.send_replace(());
            }
        }
    }

    /// Evaluates `pred` while holding the registry lock; if it returns `true`,
    /// releases all remaining keys atomically and returns `true`.
    pub fn release_if(&self, pred: impl FnOnce() -> bool) -> bool {
        let mut held = self.held.lock();
        let mut table = self.registry.table.lock();
        if !pred() {
            return false;
        }
        let mut wake_reload = false;
        let mut changed = false;
        for kind in held.drain(..) {
            if table.exclusive.remove(&kind) {
                changed = true;
                wake_reload |= kind.wakes_reload();
            }
        }
        if changed {
            self.registry.publish_locked(&table);
        }
        drop(table);
        drop(held);
        if changed {
            self.registry.notify.notify_waiters();
            if wake_reload {
                let _ = self.registry.reload_wake.send_replace(());
            }
        }
        true
    }

    pub fn holds_core_admission(&self) -> bool {
        self.held.lock().iter().any(OpKind::is_core_admission)
    }

    #[cfg(test)]
    pub(crate) fn for_test(kind: OpKind) -> Self {
        let (tx, _rx) = tokio::sync::watch::channel(());
        let registry = OpRegistry::new(tx);
        registry
            .try_acquire_one(kind)
            .expect("fresh test registry must be idle")
    }
}

impl Drop for OpGuard {
    fn drop(&mut self) {
        let held = std::mem::take(self.held.get_mut());
        if held.is_empty() {
            return;
        }
        let mut table = self.registry.table.lock();
        let mut wake_reload = false;
        let mut changed = false;
        for kind in held {
            if table.exclusive.remove(&kind) {
                changed = true;
                wake_reload |= kind.wakes_reload();
            }
        }
        if changed {
            self.registry.publish_locked(&table);
        }
        drop(table);
        if changed {
            self.registry.notify.notify_waiters();
            if wake_reload {
                let _ = self.registry.reload_wake.send_replace(());
            }
        }
    }
}

/// RAII guard for ref-counted overlapping operations (`Doctor`, `TrafficQuery`).
pub struct SharedOpGuard {
    registry: Arc<OpRegistry>,
    kind: OpKind,
}

impl Drop for SharedOpGuard {
    fn drop(&mut self) {
        let mut table = self.registry.table.lock();
        let mut removed = false;
        if let Some(count) = table.shared.get_mut(&self.kind) {
            if *count <= 1 {
                table.shared.remove(&self.kind);
                removed = true;
            } else {
                *count -= 1;
            }
        }
        if removed {
            self.registry.publish_locked(&table);
        }
        drop(table);
        if removed {
            self.registry.notify.notify_waiters();
            if self.kind.wakes_reload() {
                let _ = self.registry.reload_wake.send_replace(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_key_try_acquire_is_atomic_and_drop_wakes_reload() {
        let (tx, mut rx) = tokio::sync::watch::channel(());
        let _ = rx.borrow_and_update();
        let registry = OpRegistry::new(tx);

        let core_guard = registry
            .try_acquire_one(OpKind::Core)
            .expect("core should be free");
        assert!(core_guard.holds_core_admission());
        assert!(registry.contains(&OpKind::Core));
        assert!(
            registry
                .try_acquire(&[OpKind::Mesh, OpKind::Core])
                .is_none(),
            "conflicting Core must prevent Mesh from being acquired"
        );
        assert!(!registry.contains(&OpKind::Mesh));

        drop(core_guard);
        assert!(registry.snapshot().is_empty());
        assert!(
            rx.has_changed().unwrap(),
            "dropping Core guard must wake reload_wake"
        );

        let test_guard = OpGuard::for_test(OpKind::Core);
        assert!(test_guard.holds_core_admission());
        let non_core = OpGuard::for_test(OpKind::Stun);
        assert!(!non_core.holds_core_admission());
    }

    #[test]
    fn probe_group_mutually_excludes_all_probe_kinds() {
        let (tx, _rx) = tokio::sync::watch::channel(());
        let registry = OpRegistry::new(tx);

        for held_kind in OpKind::PROBE_GROUP {
            let guard = registry
                .try_acquire_probe(held_kind.clone(), &[], [])
                .expect("probe group should be free");
            assert!(registry.snapshot().is_probing());
            for other_kind in OpKind::PROBE_GROUP {
                assert!(
                    registry
                        .try_acquire_probe(other_kind.clone(), &[], [])
                        .is_none(),
                    "{held_kind:?} must exclude {other_kind:?}"
                );
            }
            drop(guard);
            assert!(!registry.snapshot().is_probing());
        }
    }

    #[test]
    fn subkeys_and_release_if_manage_partial_and_conditional_releases() {
        let (tx, _rx) = tokio::sync::watch::channel(());
        let registry = OpRegistry::new(tx);

        let guard = registry
            .try_acquire_probe(
                OpKind::Latency,
                &[],
                [
                    OpKind::LatencyTarget("node-a".into()),
                    OpKind::LatencyTarget("node-b".into()),
                ],
            )
            .unwrap();
        guard.add_subkey(OpKind::DownloadTarget("node-c".into()));
        let snap = registry.snapshot();
        assert!(snap.has_latency_target("node-a"));
        assert!(snap.has_latency_target("node-b"));
        assert!(snap.has_download_target("node-c"));

        guard.release_key(&OpKind::LatencyTarget("node-a".into()));
        let snap = registry.snapshot();
        assert!(!snap.has_latency_target("node-a"));
        assert!(snap.has_latency_target("node-b"));
        assert!(snap.contains(&OpKind::Latency));

        assert!(!guard.release_if(|| false));
        assert!(registry.contains(&OpKind::Latency));

        drop(guard);
        assert!(registry.snapshot().is_empty());
    }

    #[test]
    fn shared_op_guard_refcounts_overlapping_holders() {
        let (tx, _rx) = tokio::sync::watch::channel(());
        let registry = OpRegistry::new(tx);

        let first = registry.track_shared(OpKind::Doctor);
        let second = registry.track_shared(OpKind::Doctor);
        assert!(registry.contains(&OpKind::Doctor));

        drop(first);
        assert!(
            registry.contains(&OpKind::Doctor),
            "second overlapping holder must keep Doctor active"
        );

        drop(second);
        assert!(!registry.contains(&OpKind::Doctor));
    }

    #[tokio::test]
    async fn acquire_async_canonicalizes_mesh_before_core_and_wakes_on_drop() {
        let (tx, _rx) = tokio::sync::watch::channel(());
        let registry = OpRegistry::new(tx);

        let blocker = registry.try_acquire_one(OpKind::Core).unwrap();
        let reg = Arc::clone(&registry);
        let waiter = tokio::spawn(async move {
            let guard = reg.acquire_async(&[OpKind::Core, OpKind::Mesh]).await;
            let held = guard.held.lock().clone();
            assert_eq!(held, vec![OpKind::Mesh, OpKind::Core]);
            assert!(reg.contains(&OpKind::Mesh));
            assert!(reg.contains(&OpKind::Core));
            guard
        });

        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(
            !registry.contains(&OpKind::Mesh),
            "blocked acquire_async must not hold Mesh while waiting for Core"
        );

        drop(blocker);
        let acquired = tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
            .await
            .expect("acquire_async should wake promptly")
            .unwrap();
        assert!(registry.contains(&OpKind::Mesh));
        assert!(registry.contains(&OpKind::Core));
        drop(acquired);
        assert!(registry.snapshot().is_empty());
    }
}
