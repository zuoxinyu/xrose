//! Engine component owning the core process manager, cached local binary status,
//! compiled configuration/validation artifacts, hot-reload debouncing and
//! receipt channels, crash recovery intent, and startup/probe status flags.
//!
//! All fields are private so sibling components cannot acquire engine locks
//! directly.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use parking_lot::Mutex;

use crate::adapters::{CompiledConfig, ValidationReport};
use crate::core::CoreManager;
use crate::core::binary::LocalBinaryStatus;

use super::published::{PublishedCell, PublishedMapped, PublishedOption};
use super::{ApplyReceipt, recovery, reload, tray};

pub(super) struct Engine {
    core: Arc<CoreManager>,
    local_binaries: Arc<PublishedCell<BTreeMap<String, LocalBinaryStatus>>>,
    reload: reload::PublishedReload,
    reload_wake: tokio::sync::watch::Sender<()>,
    reload_done_tx: tokio::sync::watch::Sender<ApplyReceipt>,
    compiled: PublishedMapped<Option<CompiledConfig>, Vec<String>>,
    compiled_json: PublishedOption<String>,
    validation: PublishedOption<ValidationReport>,
    core_generation: AtomicU64,
    apply_seq: AtomicU64,
    core_recovery: Mutex<recovery::CoreRecovery>,
    network_recovering: AtomicBool,
    startup_started: AtomicBool,
    last_start_failed: AtomicBool,
    failed_proxy_probe: Mutex<Option<tray::ProbeTarget>>,
}

impl Engine {
    pub(super) fn new(core: Arc<CoreManager>, reload_wake: tokio::sync::watch::Sender<()>) -> Self {
        let (reload_done_tx, _) = tokio::sync::watch::channel(ApplyReceipt::default());
        Self {
            core,
            local_binaries: Arc::new(PublishedCell::default()),
            reload: reload::PublishedReload::default(),
            reload_wake,
            reload_done_tx,
            compiled: PublishedMapped::new(None, |c| {
                c.as_ref().map(|c| c.warnings.clone()).unwrap_or_default()
            }),
            compiled_json: PublishedOption::new(None),
            validation: PublishedOption::new(None),
            core_generation: AtomicU64::new(0),
            apply_seq: AtomicU64::new(0),
            core_recovery: Mutex::new(recovery::CoreRecovery::default()),
            network_recovering: AtomicBool::new(false),
            startup_started: AtomicBool::new(false),
            last_start_failed: AtomicBool::new(false),
            failed_proxy_probe: Mutex::new(None),
        }
    }

    pub(super) fn core(&self) -> &Arc<CoreManager> {
        &self.core
    }

    pub(super) fn local_binaries_arc(&self) -> Arc<BTreeMap<String, LocalBinaryStatus>> {
        self.local_binaries.load()
    }

    pub(super) fn local_binaries_cell(
        &self,
    ) -> Arc<PublishedCell<BTreeMap<String, LocalBinaryStatus>>> {
        self.local_binaries.clone()
    }

    pub(super) fn reload_status(&self) -> (bool, bool) {
        self.reload.status()
    }

    pub(super) fn with_reload<T>(&self, f: impl FnOnce(&mut reload::ReloadState) -> T) -> T {
        let mut guard = self.reload.lock();
        f(&mut guard)
    }

    pub(super) fn subscribe_reload_wake(&self) -> tokio::sync::watch::Receiver<()> {
        self.reload_wake.subscribe()
    }

    pub(super) fn wake_reload(&self) {
        self.reload_wake.send_replace(());
    }

    pub(super) fn subscribe_reload_done(&self) -> tokio::sync::watch::Receiver<ApplyReceipt> {
        self.reload_done_tx.subscribe()
    }

    pub(super) fn send_apply_receipt(&self, receipt: ApplyReceipt) {
        let _ = self.reload_done_tx.send(receipt);
    }

    pub(super) fn validation_arc(&self) -> Option<Arc<ValidationReport>> {
        self.validation.load()
    }

    pub(super) fn set_validation(&self, report: Option<ValidationReport>) {
        *self.validation.write() = report;
    }

    pub(super) fn compiled_warnings_arc(&self) -> Arc<Vec<String>> {
        self.compiled.load()
    }

    pub(super) fn compiled_clone(&self) -> Option<CompiledConfig> {
        self.compiled.read().clone()
    }

    pub(super) fn compiled_json_arc(&self) -> Option<Arc<String>> {
        self.compiled_json.load()
    }

    pub(super) fn set_compiled(&self, compiled: Option<CompiledConfig>, json: Option<String>) {
        *self.compiled_json.write() = json;
        *self.compiled.write() = compiled;
    }

    pub(super) fn clear_compiled_and_reload(&self) {
        self.validation.write().take();
        self.compiled.write().take();
        self.compiled_json.write().take();
        *self.reload.lock() = Default::default();
    }

    pub(super) fn core_generation(&self) -> u64 {
        self.core_generation.load(Ordering::Acquire)
    }

    pub(super) fn bump_core_generation(&self) -> u64 {
        self.core_generation.fetch_add(1, Ordering::AcqRel)
    }

    pub(super) fn apply_seq(&self) -> u64 {
        self.apply_seq.load(Ordering::SeqCst)
    }

    pub(super) fn next_apply_seq(&self) -> u64 {
        self.apply_seq.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub(super) fn with_recovery<T>(&self, f: impl FnOnce(&mut recovery::CoreRecovery) -> T) -> T {
        let mut guard = self.core_recovery.lock();
        f(&mut guard)
    }

    pub(super) fn is_network_recovering(&self) -> bool {
        self.network_recovering.load(Ordering::Acquire)
    }

    pub(super) fn swap_network_recovering(&self, recovering: bool) -> bool {
        self.network_recovering.swap(recovering, Ordering::AcqRel)
    }

    #[cfg(test)]
    pub(super) fn set_network_recovering_for_test(&self, recovering: bool) {
        self.network_recovering.store(recovering, Ordering::Release);
    }

    pub(super) fn startup_started(&self) -> bool {
        self.startup_started.load(Ordering::Acquire)
    }

    pub(super) fn claim_startup(&self) -> bool {
        !self.startup_started.swap(true, Ordering::SeqCst)
    }

    pub(super) fn last_start_failed(&self) -> bool {
        self.last_start_failed.load(Ordering::Relaxed)
    }

    pub(super) fn set_last_start_failed(&self, failed: bool) {
        self.last_start_failed.store(failed, Ordering::Relaxed);
    }

    pub(super) fn failed_proxy_probe_clone(&self) -> Option<tray::ProbeTarget> {
        self.failed_proxy_probe.lock().clone()
    }

    pub(super) fn set_failed_proxy_probe(&self, target: Option<tray::ProbeTarget>) {
        *self.failed_proxy_probe.lock() = target;
    }
}

#[cfg(test)]
mod tests {
    use crate::model::CoreKind;
    use crate::paths::AppPaths;
    use crate::service::AppService;

    #[test]
    fn snapshot_uses_cached_binary_manifest_without_disk_reads() {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::with_paths(AppPaths::from_root(dir.path())).unwrap();
        let dummy = dir.path().join("dummy-sing-box");
        std::fs::write(&dummy, b"stub").unwrap();
        service.adopt_binary(CoreKind::SingBox, "1.12.0", &dummy);
        assert_eq!(service.snapshot().binaries.len(), 1);

        std::fs::remove_file(service.paths().binaries_manifest()).unwrap();
        assert_eq!(service.snapshot().binaries.len(), 1);

        service.remove_binary(CoreKind::SingBox, "1.12.0");
        assert!(service.snapshot().binaries.is_empty());
    }
}
