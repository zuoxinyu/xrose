//! Telemetry component owning live traffic history, published `RuntimeView`,
//! connections & flow rate tracking, Clash proxy states, VPN endpoint runtime
//! state, failed-connection tracker, diagnostic recording, link tracer, and
//! persistent traffic statistics state.
//!
//! All fields are private so sibling components cannot acquire telemetry locks
//! directly.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::{Mutex, RwLock};

use crate::diagnostics::DiagnosticRecording;
use crate::failed_connections::{FailedConnectionTracker, FailedConnectionsView};
use crate::flow::{FlowObservation, FlowRateTracker, LiveTraffic};
use crate::runtime::{
    ClashConnection, ClashProxy, TrafficHistory, TrafficSample, VpnEndpointRuntime,
};
use crate::trace::{TraceSession, TraceTarget};
use crate::traffic_statistics::CoreEpoch;

use super::published::{PublishedArc, PublishedCell, PublishedOption};
use super::{RuntimeView, traffic_statistics, vpn_auth};

#[derive(Default)]
struct ConnectionState {
    rows: Arc<Vec<ClashConnection>>,
    live: Arc<LiveTraffic>,
}

impl ConnectionState {
    fn clear(&mut self) {
        *self = Self::default();
    }
}

pub(super) struct Telemetry {
    traffic: Mutex<TrafficHistory>,
    published_runtime: arc_swap::ArcSwap<RuntimeView>,
    statistics: traffic_statistics::StatisticsState,
    connections: RwLock<ConnectionState>,
    rate_tracker: Mutex<(Option<CoreEpoch>, FlowRateTracker)>,
    proxies: RwLock<Arc<BTreeMap<String, ClashProxy>>>,
    vpn_endpoints: RwLock<BTreeMap<String, VpnEndpointRuntime>>,
    vpn_monitor: Mutex<vpn_auth::VpnMonitorState>,
    failed_connections: Mutex<FailedConnectionTracker>,
    failed_connections_view: PublishedArc<FailedConnectionsView>,
    recording: PublishedCell<DiagnosticRecording>,
    trace: PublishedOption<TraceSession>,
    trace_generation: AtomicU64,
}

impl Telemetry {
    pub(super) fn new(statistics_enabled: bool) -> Self {
        Self {
            traffic: Mutex::new(TrafficHistory::new(180)),
            published_runtime: arc_swap::ArcSwap::from_pointee(RuntimeView::default()),
            statistics: traffic_statistics::StatisticsState::new(statistics_enabled),
            connections: RwLock::new(ConnectionState::default()),
            rate_tracker: Mutex::new((None, FlowRateTracker::default())),
            proxies: RwLock::new(Arc::new(BTreeMap::new())),
            vpn_endpoints: RwLock::new(BTreeMap::new()),
            vpn_monitor: Mutex::new(vpn_auth::VpnMonitorState::default()),
            failed_connections: Mutex::new(FailedConnectionTracker::new()),
            failed_connections_view: PublishedArc::new(Arc::new(FailedConnectionsView::default())),
            recording: PublishedCell::new(DiagnosticRecording::default()),
            trace: PublishedOption::new(None),
            trace_generation: AtomicU64::new(0),
        }
    }

    pub(super) fn statistics(&self) -> &traffic_statistics::StatisticsState {
        &self.statistics
    }

    pub(super) fn published_runtime_arc(&self) -> Arc<RuntimeView> {
        self.published_runtime.load_full()
    }

    pub(super) fn publish_runtime_view(
        &self,
        privacy_mode: bool,
        running_proxy_node: Option<String>,
        managed_nodes: BTreeMap<String, String>,
    ) {
        let (up_total, down_total, up_speed, down_speed, history) = {
            let traffic = self.traffic.lock();
            let (up_total, down_total, up_speed, down_speed) = traffic.snapshot();
            let history = traffic.samples();
            (up_total, down_total, up_speed, down_speed, history)
        };
        let (connections, live_traffic) = {
            let state = self.connections.read();
            (state.rows.clone(), state.live.clone())
        };
        let vpn_endpoints = {
            let map = self.vpn_endpoints.read();
            if privacy_mode {
                map.iter()
                    .map(|(k, v)| (k.clone(), v.masked_for_privacy()))
                    .collect()
            } else {
                map.clone()
            }
        };
        let proxies = self.proxies.read().as_ref().clone();
        let runtime = RuntimeView {
            running_proxy_node,
            managed_nodes,
            connections,
            live_traffic,
            proxies,
            vpn_endpoints,
            up_total,
            down_total,
            up_speed,
            down_speed,
            history,
            error: None,
        };
        self.published_runtime.store(Arc::new(runtime));
    }

    pub(super) fn reset_runtime_telemetry(&self) {
        self.traffic.lock().reset();
        self.connections.write().clear();
        *self.proxies.write() = Default::default();
    }

    pub(super) fn sample_traffic(&self, uplink: u64, downlink: u64) -> TrafficSample {
        self.traffic.lock().sample(uplink, downlink)
    }

    pub(super) fn proxies_arc(&self) -> Arc<BTreeMap<String, ClashProxy>> {
        self.proxies.read().clone()
    }

    pub(super) fn set_proxy_now(&self, group_tag: String, outbound_tag: String) {
        let mut proxies = self.proxies.write();
        Arc::make_mut(&mut proxies)
            .entry(group_tag)
            .or_default()
            .now = Some(outbound_tag);
    }

    pub(super) fn replace_proxies_if_unchanged(
        &self,
        previous: &Arc<BTreeMap<String, ClashProxy>>,
        next: BTreeMap<String, ClashProxy>,
        epoch_still_valid: impl FnOnce() -> bool,
    ) -> bool {
        let mut proxies = self.proxies.write();
        if Arc::ptr_eq(previous, &proxies) && epoch_still_valid() {
            *proxies = Arc::new(next);
            true
        } else {
            false
        }
    }

    pub(super) fn rate_tracker_matches_epoch(&self, epoch: &Option<CoreEpoch>) -> bool {
        epoch.is_some() && &self.rate_tracker.lock().0 == epoch
    }

    pub(super) fn observe_connection_rates(
        &self,
        epoch: Option<CoreEpoch>,
        connections: &[ClashConnection],
    ) -> (bool, LiveTraffic) {
        let mut epoch_changed = false;
        let mut tracking = self.rate_tracker.lock();
        let (previous_epoch, tracker) = &mut *tracking;
        if *previous_epoch != epoch {
            epoch_changed = true;
            *tracker = Default::default();
            *previous_epoch = epoch;
        }
        let live = tracker.observe(
            connections.iter().map(FlowObservation::from),
            std::time::Instant::now(),
            chrono::Utc::now(),
        );
        (epoch_changed, live)
    }

    pub(super) fn replace_connections_and_record(
        &self,
        connections: Vec<ClashConnection>,
        live: LiveTraffic,
        now: i64,
    ) {
        self.recording.lock().observe(&connections, now);
        *self.connections.write() = ConnectionState {
            rows: Arc::new(connections),
            live: Arc::new(live),
        };
    }

    pub(super) fn vpn_endpoint_tag(&self, node_id: &str) -> Option<String> {
        self.vpn_endpoints
            .read()
            .get(node_id)
            .map(|rt| rt.endpoint_tag.clone())
    }

    pub(super) fn clear_vpn_endpoints(&self) {
        self.vpn_endpoints.write().clear();
    }

    pub(super) fn set_vpn_endpoints(&self, map: BTreeMap<String, VpnEndpointRuntime>) {
        *self.vpn_endpoints.write() = map;
    }

    pub(super) fn with_vpn_monitor<T>(
        &self,
        f: impl FnOnce(&mut vpn_auth::VpnMonitorState) -> T,
    ) -> T {
        let mut guard = self.vpn_monitor.lock();
        f(&mut guard)
    }

    pub(super) fn stop_vpn_monitor(&self) {
        self.vpn_monitor.lock().stop();
        self.vpn_endpoints.write().clear();
    }

    pub(super) fn failed_connections_view_arc(&self) -> Arc<FailedConnectionsView> {
        self.failed_connections_view.load()
    }

    pub(super) fn with_failed_connections<T>(
        &self,
        f: impl FnOnce(&mut FailedConnectionTracker) -> T,
    ) -> T {
        let mut guard = self.failed_connections.lock();
        f(&mut guard)
    }

    pub(super) fn set_failed_connections_view(&self, view: FailedConnectionsView) {
        *self.failed_connections_view.write() = Arc::new(view);
    }

    pub(super) fn recording_arc(&self) -> Arc<DiagnosticRecording> {
        self.recording.load()
    }

    pub(super) fn start_recording(&self, now: i64) {
        let rows = self.connections.read().rows.clone();
        let mut recording = self.recording.lock();
        if recording.active {
            return;
        }
        recording.start(now);
        recording.observe(&rows, now);
    }

    pub(super) fn stop_recording(&self, now: i64) {
        self.recording.lock().stop(now);
    }

    pub(super) fn clear_recording(&self) {
        *self.recording.lock() = DiagnosticRecording::default();
    }

    pub(super) fn clone_recording(&self) -> DiagnosticRecording {
        self.recording.lock().clone()
    }

    pub(super) fn trace_arc(&self) -> Option<Arc<TraceSession>> {
        self.trace.load()
    }

    pub(super) fn start_trace_session(&self, parsed: &TraceTarget) -> TraceSession {
        let id = self.trace_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let session = TraceSession::new(id, parsed);
        *self.trace.write() = Some(session.clone());
        session
    }

    pub(super) fn clear_trace(&self) {
        self.trace_generation.fetch_add(1, Ordering::SeqCst);
        *self.trace.write() = None;
    }

    pub(super) fn publish_trace(&self, session: &TraceSession) {
        let published = {
            let mut guard = self.trace.write();
            let current = guard.as_ref().map(|current| current.id);
            if current == Some(session.id) {
                if std::env::var_os("XROSE_DEBUG_TRACE").is_some() {
                    eprintln!(
                        "[trace] publish {:?} success={:?} summary={:?}",
                        session.phase, session.success, session.summary
                    );
                }
                *guard = Some(session.clone());
                true
            } else {
                if std::env::var_os("XROSE_DEBUG_TRACE").is_some() {
                    eprintln!(
                        "[trace] drop publish id {} current {:?}",
                        session.id, current
                    );
                }
                false
            }
        };
        if published {
            self.recording.lock().observe_trace(session);
        }
    }

    pub(super) fn is_trace_current(&self, id: u64) -> bool {
        self.trace.read().as_ref().map(|s| s.id) == Some(id)
    }

    pub(super) fn inspect_recorded_trace(&self, id: u64) {
        let trace = self
            .recording
            .lock()
            .traces
            .iter()
            .find(|trace| trace.id == id)
            .cloned();
        if let Some(mut trace) = trace {
            // A fresh id prevents a cancelled probe from publishing into replay.
            trace.id = self.trace_generation.fetch_add(1, Ordering::SeqCst) + 1;
            *self.trace.write() = Some(trace);
        }
    }

    #[cfg(test)]
    pub(super) fn seed_trace_for_test(&self, session: TraceSession) {
        self.trace_generation.store(session.id, Ordering::SeqCst);
        *self.trace.write() = Some(session);
    }
}

#[cfg(test)]
mod tests {
    use crate::paths::AppPaths;
    use crate::service::AppService;
    use crate::trace::{self, TracePhase, TraceSession};
    use crate::util::now_unix;

    fn service() -> (AppService, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::with_paths(AppPaths::from_root(dir.path())).unwrap();
        (service, dir)
    }

    #[test]
    fn recording_captures_finished_traces_and_replay_cancels_old_publishers() {
        let (service, _dir) = service();
        service.start_recording();
        let target = trace::parse_target("tcp://192.0.2.1:443").unwrap();
        let mut session = TraceSession::new(1, &target);
        service.inner.telemetry.seed_trace_for_test(session.clone());
        service.publish_trace(&session);
        assert!(service.snapshot().recording.traces.is_empty());
        session.phase = TracePhase::Failed;
        session.finished_at = Some(now_unix());
        session.success = Some(false);
        service.publish_trace(&session);
        service.publish_trace(&session);
        assert_eq!(service.snapshot().recording.traces.len(), 1);
        service.stop_recording();
        service.inspect_recorded_trace(1);
        assert_ne!(service.trace_snapshot().unwrap().id, 1);
        service.publish_trace(&session);
        assert_ne!(service.trace_snapshot().unwrap().id, 1);
        service.clear_recording();
        assert!(service.snapshot().recording.traces.is_empty());
    }
}
