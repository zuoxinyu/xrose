//! Probes component owning latency cache, HTTP download results, node IP
//! location cache, health engine & privacy-masked health views, and daily probe
//! budget tracking.
//!
//! All fields are private so sibling components cannot acquire probe locks
//! directly.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::Datelike;
use parking_lot::{Mutex, RwLock};

use crate::runtime::health::{HealthEngine, NodeHealthView};
use crate::runtime::location::NodeLocation;
use crate::runtime::probe::DownloadResult;
use crate::storage::{LatencyEntry, Store};

use super::published::PublishedCell;

#[derive(Debug, Clone, Copy, Default)]
struct ProbeBudgetCache {
    year: i32,
    ordinal: u32,
    used_bytes: u64,
}

pub(super) struct Probes {
    latency: PublishedCell<BTreeMap<String, LatencyEntry>>,
    health: Mutex<HealthEngine>,
    health_views: RwLock<Arc<BTreeMap<String, NodeHealthView>>>,
    published_health_views: arc_swap::ArcSwap<BTreeMap<String, NodeHealthView>>,
    probe_budget: arc_swap::ArcSwap<ProbeBudgetCache>,
    downloads: PublishedCell<BTreeMap<String, DownloadResult>>,
    node_locations: PublishedCell<BTreeMap<String, NodeLocation>>,
}

impl Probes {
    pub(super) fn new(
        store: &Store,
        initial_latency: BTreeMap<String, LatencyEntry>,
        initial_privacy: bool,
        now: i64,
    ) -> Self {
        let mut health_engine = HealthEngine::new();
        if let Ok((samples, buckets, reachability)) = store.load_health_snapshot(now) {
            health_engine.load_persisted(samples, buckets, reachability, now);
        }
        let initial_health_views = Arc::new(health_engine.build_all_views(now));
        let initial_published_health = Self::mask_views(&initial_health_views, initial_privacy);
        let now_local = chrono::Local::now();
        let budget_day = now_local.format("%Y-%m-%d").to_string();
        let probe_budget_used = store.probe_budget_usage(&budget_day);
        let probe_budget = arc_swap::ArcSwap::from_pointee(ProbeBudgetCache {
            year: now_local.year(),
            ordinal: now_local.ordinal(),
            used_bytes: probe_budget_used,
        });
        Self {
            latency: PublishedCell::new(initial_latency),
            health: Mutex::new(health_engine),
            health_views: RwLock::new(initial_health_views),
            published_health_views: arc_swap::ArcSwap::new(initial_published_health),
            probe_budget,
            downloads: PublishedCell::new(BTreeMap::new()),
            node_locations: PublishedCell::new(BTreeMap::new()),
        }
    }

    fn mask_views(
        views: &Arc<BTreeMap<String, NodeHealthView>>,
        privacy_mode: bool,
    ) -> Arc<BTreeMap<String, NodeHealthView>> {
        if privacy_mode {
            Arc::new(
                views
                    .iter()
                    .map(|(k, v)| (k.clone(), v.masked_for_privacy()))
                    .collect(),
            )
        } else {
            views.clone()
        }
    }

    pub(super) fn latency_arc(&self) -> Arc<BTreeMap<String, LatencyEntry>> {
        self.latency.load()
    }

    pub(super) fn insert_latency(&self, key: String, entry: LatencyEntry) {
        self.latency.write().insert(key, entry);
    }

    pub(super) fn remove_latency(&self, key: &str) {
        self.latency.write().remove(key);
    }

    pub(super) fn remove_latencies(&self, keys: &[String]) {
        let mut latency = self.latency.write();
        for key in keys {
            latency.remove(key);
        }
    }

    pub(super) fn clear_latency(&self) {
        self.latency.write().clear();
    }

    pub(super) fn downloads_arc(&self) -> Arc<BTreeMap<String, DownloadResult>> {
        self.downloads.load()
    }

    pub(super) fn insert_download(&self, key: String, entry: DownloadResult) {
        self.downloads.write().insert(key, entry);
    }

    pub(super) fn remove_download(&self, key: &str) {
        self.downloads.write().remove(key);
    }

    pub(super) fn node_locations_arc(&self) -> Arc<BTreeMap<String, NodeLocation>> {
        self.node_locations.load()
    }

    pub(super) fn get_node_location(&self, key: &str) -> Option<NodeLocation> {
        self.node_locations.read().get(key).cloned()
    }

    pub(super) fn insert_node_location(&self, key: String, location: NodeLocation) {
        self.node_locations.write().insert(key, location);
    }

    pub(super) fn with_node_locations_mut<T>(
        &self,
        f: impl FnOnce(&mut BTreeMap<String, NodeLocation>) -> T,
    ) -> T {
        let mut guard = self.node_locations.write();
        f(&mut guard)
    }

    pub(super) fn published_health_views_arc(&self) -> Arc<BTreeMap<String, NodeHealthView>> {
        self.published_health_views.load_full()
    }

    pub(super) fn health_views_arc(&self) -> Arc<BTreeMap<String, NodeHealthView>> {
        self.health_views.read().clone()
    }

    pub(super) fn with_health<T>(&self, f: impl FnOnce(&mut HealthEngine) -> T) -> T {
        let mut guard = self.health.lock();
        f(&mut guard)
    }

    pub(super) fn publish_health_views(&self, privacy_mode: bool) {
        let views = self.health_views.read().clone();
        self.published_health_views
            .store(Self::mask_views(&views, privacy_mode));
    }

    pub(super) fn replace_health_views(
        &self,
        views: BTreeMap<String, NodeHealthView>,
        privacy_mode: bool,
    ) {
        let arc = Arc::new(views);
        *self.health_views.write() = arc.clone();
        self.published_health_views
            .store(Self::mask_views(&arc, privacy_mode));
    }

    pub(super) fn update_health_view(
        &self,
        key: &str,
        view: Option<NodeHealthView>,
        privacy_mode: bool,
    ) {
        let arc = {
            let mut views = self.health_views.write();
            let map = Arc::make_mut(&mut *views);
            match view {
                Some(v) => {
                    map.insert(key.to_owned(), v);
                }
                None => {
                    map.remove(key);
                }
            }
            views.clone()
        };
        self.published_health_views
            .store(Self::mask_views(&arc, privacy_mode));
    }

    pub(super) fn update_health_views(
        &self,
        updates: Vec<(String, Option<NodeHealthView>)>,
        privacy_mode: bool,
    ) {
        let arc = {
            let mut views = self.health_views.write();
            let map = Arc::make_mut(&mut *views);
            for (k, view) in updates {
                match view {
                    Some(v) => {
                        map.insert(k, v);
                    }
                    None => {
                        map.remove(&k);
                    }
                }
            }
            views.clone()
        };
        self.published_health_views
            .store(Self::mask_views(&arc, privacy_mode));
    }

    pub(super) fn remove_health_views(&self, keys: &[String], privacy_mode: bool) {
        let arc = {
            let mut views = self.health_views.write();
            let map = Arc::make_mut(&mut *views);
            for key in keys {
                map.remove(key);
            }
            views.clone()
        };
        self.published_health_views
            .store(Self::mask_views(&arc, privacy_mode));
    }

    pub(super) fn clear_health_views(&self, privacy_mode: bool) {
        let arc = Arc::default();
        *self.health_views.write() = Arc::clone(&arc);
        self.published_health_views
            .store(Self::mask_views(&arc, privacy_mode));
    }

    pub(super) fn current_probe_budget_used(&self) -> u64 {
        let now = chrono::Local::now();
        let cached = self.probe_budget.load();
        if cached.year == now.year() && cached.ordinal == now.ordinal() {
            cached.used_bytes
        } else {
            0
        }
    }

    pub(super) fn set_probe_budget_cache(&self, year: i32, ordinal: u32, used_bytes: u64) {
        self.probe_budget.store(Arc::new(ProbeBudgetCache {
            year,
            ordinal,
            used_bytes,
        }));
    }
}

#[cfg(test)]
mod tests {
    use crate::paths::AppPaths;
    use crate::service::{AppService, OpKind};

    fn service() -> (AppService, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::with_paths(AppPaths::from_root(dir.path())).unwrap();
        (service, dir)
    }

    #[test]
    fn cross_day_probe_budget_rollover_does_not_touch_sqlite() {
        let (service, _dir) = service();
        service.set_probe_budget_cache_for_test(2000, 1, 524_288);
        let _conn = service.inner.store.lock_connection_for_test();

        let (tx, rx) = std::sync::mpsc::channel();
        let reader = service.clone();
        let handle = std::thread::spawn(move || {
            let _ = tx.send(reader.snapshot().probe_budget_used_bytes);
        });

        let used = rx
            .recv_timeout(std::time::Duration::from_millis(500))
            .expect("snapshot blocked on SQLite during cross-day probe budget rollover");
        assert_eq!(used, 0);
        drop(_conn);
        handle.join().unwrap();
    }

    #[test]
    fn empty_location_batch_clears_busy_without_lookup() {
        let (service, _dir) = service();
        service.request_all_node_locations_with(|_, _| async { panic!("empty batch") });
        assert!(!service.is_busy(&OpKind::NodeLocations));
    }
}
