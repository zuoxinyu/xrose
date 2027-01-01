//! System integration component owning OS proxy manager, request queue, PAC
//! server, macOS proxy observation, privilege helper status/locks, and binary
//! install serialization lock.
//!
//! All fields are private so sibling components cannot acquire system locks
//! directly.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::{Mutex, RwLock};

use crate::paths::AppPaths;
use crate::system::privilege::{self, HelperStatus};
use crate::system::{self, PacServer, ProxyBackend, ProxyManager};

use super::published::PublishedMappedOption;
use super::{PlatformInfo, system_proxy};

struct PublishedHelper {
    inner: RwLock<HelperStatus>,
    published: arc_swap::ArcSwap<PlatformInfo>,
    proxy_backend: String,
    log_dir: String,
    data_dir: String,
}

impl PublishedHelper {
    fn new(
        initial: HelperStatus,
        proxy_backend: String,
        log_dir: String,
        data_dir: String,
    ) -> Self {
        let info = Self::build(&initial, &proxy_backend, &log_dir, &data_dir);
        Self {
            inner: RwLock::new(initial),
            published: arc_swap::ArcSwap::from_pointee(info),
            proxy_backend,
            log_dir,
            data_dir,
        }
    }

    fn build(
        helper: &HelperStatus,
        proxy_backend: &str,
        log_dir: &str,
        data_dir: &str,
    ) -> PlatformInfo {
        PlatformInfo {
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            proxy_backend: proxy_backend.to_owned(),
            elevated: helper.elevated,
            helper_available: helper.running,
            helper_installed: helper.installed,
            helper_needs_update: helper.needs_update,
            helper_supported: helper.supported,
            helper_detail: helper.detail.clone(),
            helper_path: helper.executable.clone(),
            helper_tun_protocol: system::tun_process::VERSION,
            helper_running_tun_protocol: helper.running_tun_protocol,
            mesh_protocol: crate::mesh::PROTOCOL_VERSION,
            helper_running_mesh_protocol: helper.running_mesh_protocol,
            database_schema: crate::storage::SCHEMA_VERSION,
            log_dir: log_dir.to_owned(),
            data_dir: data_dir.to_owned(),
        }
    }

    fn platform(&self) -> Arc<PlatformInfo> {
        self.published.load_full()
    }

    fn read(&self) -> parking_lot::RwLockReadGuard<'_, HelperStatus> {
        self.inner.read()
    }

    fn write(&self) -> PublishedHelperGuard<'_> {
        PublishedHelperGuard {
            guard: self.inner.write(),
            parent: self,
        }
    }
}

struct PublishedHelperGuard<'a> {
    guard: parking_lot::RwLockWriteGuard<'a, HelperStatus>,
    parent: &'a PublishedHelper,
}

impl std::ops::Deref for PublishedHelperGuard<'_> {
    type Target = HelperStatus;
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl std::ops::DerefMut for PublishedHelperGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl Drop for PublishedHelperGuard<'_> {
    fn drop(&mut self) {
        let info = PublishedHelper::build(
            &self.guard,
            &self.parent.proxy_backend,
            &self.parent.log_dir,
            &self.parent.data_dir,
        );
        self.parent.published.store(Arc::new(info));
    }
}

pub(super) struct SystemIntegration {
    proxy: Mutex<ProxyManager>,
    proxy_backend: ProxyBackend,
    #[cfg(target_os = "macos")]
    proxy_observation: Arc<RwLock<system::proxy::observer::Observation>>,
    proxy_requests: Mutex<system_proxy::Requests>,
    pac: PublishedMappedOption<Option<PacServer>, String>,
    helper: PublishedHelper,
    helper_lock: tokio::sync::Mutex<()>,
    helper_update_attempted: AtomicBool,
    install_lock: tokio::sync::Mutex<()>,
}

impl SystemIntegration {
    pub(super) fn new(paths: &AppPaths) -> Self {
        let proxy = ProxyManager::new(paths.proxy_snapshot());
        let proxy_backend = proxy.backend();
        let helper = PublishedHelper::new(
            privilege::initial_status(),
            proxy_backend.label().to_string(),
            paths.logs_dir().display().to_string(),
            paths.data_dir.display().to_string(),
        );
        Self {
            proxy: Mutex::new(proxy),
            proxy_backend,
            #[cfg(target_os = "macos")]
            proxy_observation: Arc::default(),
            proxy_requests: Mutex::new(system_proxy::Requests::default()),
            pac: PublishedMappedOption::new(None, |pac| pac.as_ref().map(|p| p.info.url.clone())),
            helper,
            helper_lock: tokio::sync::Mutex::new(()),
            helper_update_attempted: AtomicBool::new(false),
            install_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub(super) fn platform_info(&self) -> Arc<PlatformInfo> {
        self.helper.platform()
    }

    pub(super) fn proxy_backend(&self) -> &ProxyBackend {
        &self.proxy_backend
    }

    pub(super) fn lock_proxy(&self) -> parking_lot::MutexGuard<'_, ProxyManager> {
        self.proxy.lock()
    }

    pub(super) fn with_proxy_requests<T>(
        &self,
        f: impl FnOnce(&mut system_proxy::Requests) -> T,
    ) -> T {
        let mut guard = self.proxy_requests.lock();
        f(&mut guard)
    }

    pub(super) fn pac_url_arc(&self) -> Option<Arc<String>> {
        self.pac.load()
    }

    pub(super) fn stop_pac(&self) {
        self.pac.lock().take();
    }

    pub(super) fn update_pac_mesh(&self, plan: &crate::mesh::coexist::CoexistencePlan) {
        if let Some(pac) = self.pac.lock().as_ref() {
            pac.update_mesh(plan);
        }
    }

    pub(super) fn upsert_pac(
        &self,
        script: String,
        port: u16,
        plan: &crate::mesh::coexist::CoexistencePlan,
    ) -> crate::Result<String> {
        let mut running = self.pac.lock();
        if let Some(server) = running.as_mut().filter(|s| s.info.port == port) {
            server.update_script(script, plan);
            Ok(server.info.url.clone())
        } else {
            let server = PacServer::start(script, port)?;
            server.update_mesh(plan);
            let url = server.info.url.clone();
            *running = Some(server);
            Ok(url)
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn clear_proxy_expected(&self) {
        self.proxy_observation.write().clear_expected();
    }

    #[cfg(target_os = "macos")]
    pub(super) fn expect_proxy(
        &self,
        host: &str,
        port: u16,
        socks: Option<(&str, u16)>,
        pac_url: Option<&str>,
    ) {
        self.proxy_observation
            .write()
            .expect(host, port, socks, pac_url);
    }

    #[cfg(target_os = "macos")]
    pub(super) fn system_proxy_status(&self) -> Option<system::proxy::SystemProxyStatus> {
        self.proxy_observation.read().status()
    }

    #[cfg(target_os = "macos")]
    pub(super) fn clone_proxy_observation(
        &self,
    ) -> Arc<RwLock<system::proxy::observer::Observation>> {
        self.proxy_observation.clone()
    }

    pub(super) fn helper_status(&self) -> HelperStatus {
        self.helper.read().clone()
    }

    pub(super) fn helper_needs_update(&self) -> bool {
        self.helper.read().needs_update
    }

    pub(super) fn set_helper_status(&self, status: HelperStatus) {
        *self.helper.write() = status;
    }

    pub(super) fn replace_helper_status_if_changed(&self, status: HelperStatus) -> bool {
        let mut guard = self.helper.write();
        let diff = *guard != status;
        *guard = status;
        diff
    }

    pub(super) async fn lock_helper(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.helper_lock.lock().await
    }

    pub(super) fn try_lock_helper(&self) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        self.helper_lock.try_lock().ok()
    }

    pub(super) fn reset_helper_update_attempted(&self) {
        self.helper_update_attempted.store(false, Ordering::SeqCst);
    }

    pub(super) fn claim_helper_update_attempt(&self) -> bool {
        !self.helper_update_attempted.swap(true, Ordering::SeqCst)
    }

    pub(super) async fn lock_install(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.install_lock.lock().await
    }

    #[cfg(test)]
    pub(super) fn set_helper_needs_update_for_test(&self, needs_update: bool) {
        self.helper.write().needs_update = needs_update;
    }
}

#[cfg(test)]
mod tests {
    use crate::paths::AppPaths;
    use crate::service::AppService;

    #[test]
    fn platform_info_publishes_helper_status_updates_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::with_paths(AppPaths::from_root(dir.path())).unwrap();
        assert!(!service.snapshot().platform.helper_needs_update);
        service.inner.system.set_helper_needs_update_for_test(true);
        assert!(service.snapshot().platform.helper_needs_update);
        assert!(service.snapshot().settings_update_available());
    }
}
