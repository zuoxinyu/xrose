//! MeshService component owning mesh controller, published `MeshView`,
//! peer sync/trust state, reconnect state, connection errors, client profile,
//! exit gateways, proxy suspension & takeover flags, exit policy revision,
//! peer preferences, TailRemote status/bridges, and Taildrop task tracking.
//!
//! All fields are private so sibling components cannot acquire mesh locks
//! directly. Config-mutating mesh workflows remain on the `AppService` facade.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use parking_lot::{Mutex, RwLock};

use crate::error::Result;
use crate::mesh::controller::MeshController;
use crate::mesh::{MeshPeerPrefs, MeshProfile};
use crate::paths::AppPaths;
use crate::storage::Store;
use crate::tailremote::TailRemoteStatus;

use super::{MeshView, mesh_gateway, mesh_reconnect, mesh_sync, mesh_tools, mesh_trust, tasks};

pub(super) struct MeshService {
    controller: MeshController,
    published: arc_swap::ArcSwap<MeshView>,
    sync: mesh_sync::SyncState,
    trust: mesh_trust::State,
    reconnect: Mutex<mesh_reconnect::ReconnectState>,
    connection_errors: RwLock<BTreeMap<String, String>>,
    client_profile: Mutex<Option<MeshProfile>>,
    gateways: tokio::sync::Mutex<BTreeMap<String, mesh_gateway::ExitGateway>>,
    proxy_suspended: AtomicBool,
    takeover_requested: AtomicBool,
    exit_policy_revision: AtomicU64,
    peer_prefs: RwLock<BTreeMap<String, MeshPeerPrefs>>,
    tailremote: RwLock<TailRemoteStatus>,
    tailremote_bridges: mesh_tools::TailRemoteBridgeManager,
    taildrop_tracker: Mutex<tasks::TaildropTracker>,
}

impl MeshService {
    pub(super) fn new(paths: &AppPaths, store: Arc<Store>) -> Result<Self> {
        let controller = MeshController::new(paths.clone(), store.clone())?;
        let peer_prefs = mesh_tools::load_peer_prefs(&store);
        let trust = mesh_trust::State::load(&store, paths);
        let initial_tailremote = TailRemoteStatus {
            host_supported: crate::tailremote::host_supported(),
            download_supported: crate::tailremote::release_asset().is_some(),
            ..Default::default()
        };
        Ok(Self {
            controller,
            published: arc_swap::ArcSwap::from_pointee(MeshView::default()),
            sync: mesh_sync::SyncState::default(),
            trust,
            reconnect: Mutex::new(mesh_reconnect::ReconnectState::default()),
            connection_errors: RwLock::new(BTreeMap::new()),
            client_profile: Mutex::new(None),
            gateways: tokio::sync::Mutex::new(BTreeMap::new()),
            proxy_suspended: AtomicBool::new(false),
            takeover_requested: AtomicBool::new(false),
            exit_policy_revision: AtomicU64::new(0),
            peer_prefs: RwLock::new(peer_prefs),
            tailremote: RwLock::new(initial_tailremote),
            tailremote_bridges: mesh_tools::TailRemoteBridgeManager::default(),
            taildrop_tracker: Mutex::new(tasks::TaildropTracker::default()),
        })
    }

    pub(super) fn controller(&self) -> &MeshController {
        &self.controller
    }

    pub(super) fn published_arc(&self) -> Arc<MeshView> {
        self.published.load_full()
    }

    pub(super) fn store_published(&self, view: MeshView) {
        self.published.store(Arc::new(view));
    }

    pub(super) fn sync(&self) -> &mesh_sync::SyncState {
        &self.sync
    }

    pub(super) fn trust(&self) -> &mesh_trust::State {
        &self.trust
    }

    pub(super) fn with_reconnect<T>(
        &self,
        f: impl FnOnce(&mut mesh_reconnect::ReconnectState) -> T,
    ) -> T {
        let mut guard = self.reconnect.lock();
        f(&mut guard)
    }

    pub(super) fn connection_errors_clone(&self) -> BTreeMap<String, String> {
        self.connection_errors.read().clone()
    }

    pub(super) fn with_connection_errors_mut<T>(
        &self,
        f: impl FnOnce(&mut BTreeMap<String, String>) -> T,
    ) -> T {
        let mut guard = self.connection_errors.write();
        f(&mut guard)
    }

    pub(super) fn client_profile_clone(&self) -> Option<MeshProfile> {
        self.client_profile.lock().clone()
    }

    pub(super) fn has_client_profile(&self) -> bool {
        self.client_profile.lock().is_some()
    }

    pub(super) fn set_client_profile(&self, profile: Option<MeshProfile>) {
        *self.client_profile.lock() = profile;
    }

    pub(super) fn take_client_profile(&self) -> Option<MeshProfile> {
        self.client_profile.lock().take()
    }

    pub(super) async fn lock_gateways(
        &self,
    ) -> tokio::sync::MutexGuard<'_, BTreeMap<String, mesh_gateway::ExitGateway>> {
        self.gateways.lock().await
    }

    pub(super) fn try_lock_gateways(
        &self,
    ) -> Option<tokio::sync::MutexGuard<'_, BTreeMap<String, mesh_gateway::ExitGateway>>> {
        self.gateways.try_lock().ok()
    }

    pub(super) fn is_proxy_suspended(&self) -> bool {
        self.proxy_suspended.load(Ordering::Acquire)
    }

    pub(super) fn set_proxy_suspended(&self, suspended: bool) {
        self.proxy_suspended.store(suspended, Ordering::Release);
    }

    pub(super) fn swap_proxy_suspended(&self, suspended: bool) -> bool {
        self.proxy_suspended.swap(suspended, Ordering::AcqRel)
    }

    pub(super) fn is_takeover_requested(&self) -> bool {
        self.takeover_requested.load(Ordering::Acquire)
    }

    pub(super) fn set_takeover_requested(&self, requested: bool) {
        self.takeover_requested.store(requested, Ordering::Release);
    }

    pub(super) fn exit_policy_revision(&self) -> u64 {
        self.exit_policy_revision.load(Ordering::Acquire)
    }

    pub(super) fn bump_exit_policy_revision(&self) -> u64 {
        self.exit_policy_revision.fetch_add(1, Ordering::AcqRel)
    }

    pub(super) fn with_peer_prefs_read<T>(
        &self,
        f: impl FnOnce(&BTreeMap<String, MeshPeerPrefs>) -> T,
    ) -> T {
        let guard = self.peer_prefs.read();
        f(&guard)
    }

    pub(super) fn with_peer_prefs_mut<T>(
        &self,
        f: impl FnOnce(&mut BTreeMap<String, MeshPeerPrefs>) -> T,
    ) -> T {
        let mut guard = self.peer_prefs.write();
        f(&mut guard)
    }

    pub(super) fn tailremote_clone(&self) -> TailRemoteStatus {
        self.tailremote.read().clone()
    }

    pub(super) fn with_tailremote_read<T>(&self, f: impl FnOnce(&TailRemoteStatus) -> T) -> T {
        let guard = self.tailremote.read();
        f(&guard)
    }

    pub(super) fn set_tailremote(&self, status: TailRemoteStatus) {
        *self.tailremote.write() = status;
    }

    pub(super) fn tailremote_bridges(&self) -> &mesh_tools::TailRemoteBridgeManager {
        &self.tailremote_bridges
    }

    pub(super) fn lock_taildrop_tracker(
        &self,
    ) -> parking_lot::MutexGuard<'_, tasks::TaildropTracker> {
        self.taildrop_tracker.lock()
    }

    pub(super) fn shutdown_local(&self) {
        self.trust.close();
        self.tailremote_bridges.clear_all();
        self.reconnect.lock().close();
    }
}

#[cfg(test)]
mod tests {
    use crate::mesh::{ForwardProtocol, MeshProfile, MeshProvider, ServiceForward};
    use crate::paths::AppPaths;
    use crate::service::{AppService, OpKind};

    #[test]
    fn service_forward_edits_preserve_profile_and_reject_stale_updates() {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::with_paths(AppPaths::from_root(dir.path())).unwrap();
        let profile = MeshProfile {
            provider: MeshProvider::Tailscale,
            ..Default::default()
        };
        service
            .inner
            .mesh
            .controller()
            .save(profile.clone())
            .unwrap();
        let rule = ServiceForward {
            protocol: ForwardProtocol::Tcp,
            port: 18080,
            target: "127.0.0.1:8080".parse().unwrap(),
            http: None,
        };
        service
            .edit_mesh_service(&profile.id, None, Some(rule.clone()))
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while service.is_busy(&OpKind::Mesh) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let saved = service
            .inner
            .mesh
            .controller()
            .profile(&profile.id)
            .unwrap();
        assert_eq!(saved.service_forwards, vec![rule.clone()]);
        assert_eq!(saved.hostname, profile.hostname);
        service
            .edit_mesh_service(&profile.id, Some(&rule), None)
            .unwrap();
        while service.is_busy(&OpKind::Mesh) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            service
                .edit_mesh_service(&profile.id, Some(&rule), None)
                .is_err()
        );
    }
}
