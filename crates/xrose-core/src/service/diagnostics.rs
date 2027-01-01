//! Diagnostics component owning doctor checks, network report snapshots, DNS
//! comparison output, privacy-masked NAT probe results, and crash recovery notes.
//!
//! All fields are private so sibling components cannot acquire diagnostic locks
//! directly.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::RwLock;

use crate::dns::probe::Comparison;
use crate::system::{DoctorCheck, nat::NatProbe, net_diag::NetworkReport};

use super::published::{PublishedArcOption, PublishedCell, PublishedOption};

pub(super) struct Diagnostics {
    doctor: PublishedCell<Vec<DoctorCheck>>,
    doctor_generation: AtomicU64,
    network_report: PublishedArcOption<NetworkReport>,
    dns_comparison: PublishedArcOption<Comparison>,
    nat_probe: RwLock<Option<NatProbe>>,
    published_nat_probe: arc_swap::ArcSwapOption<NatProbe>,
    recovery_note: PublishedOption<String>,
}

impl Default for Diagnostics {
    fn default() -> Self {
        Self {
            doctor: PublishedCell::new(Vec::new()),
            doctor_generation: AtomicU64::new(0),
            network_report: PublishedArcOption::new(None),
            dns_comparison: PublishedArcOption::new(None),
            nat_probe: RwLock::new(None),
            published_nat_probe: arc_swap::ArcSwapOption::empty(),
            recovery_note: PublishedOption::new(None),
        }
    }
}

impl Diagnostics {
    pub(super) fn doctor_arc(&self) -> Arc<Vec<DoctorCheck>> {
        self.doctor.load()
    }

    pub(super) fn next_doctor_generation(&self) -> u64 {
        self.doctor_generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub(super) fn set_doctor_if_current(&self, generation: u64, checks: Vec<DoctorCheck>) {
        if self.doctor_generation.load(Ordering::SeqCst) == generation {
            *self.doctor.write() = checks;
        }
    }

    pub(super) fn network_report_arc(&self) -> Option<Arc<NetworkReport>> {
        self.network_report.load()
    }

    pub(super) fn has_network_report(&self) -> bool {
        self.network_report.read().is_some()
    }

    pub(super) fn set_network_report(&self, report: NetworkReport) {
        *self.network_report.write() = Some(Arc::new(report));
    }

    pub(super) fn dns_comparison_arc(&self) -> Option<Arc<Comparison>> {
        self.dns_comparison.load()
    }

    pub(super) fn clear_dns_comparison(&self) {
        *self.dns_comparison.write() = None;
    }

    pub(super) fn set_dns_comparison(&self, comparison: Comparison) {
        *self.dns_comparison.write() = Some(Arc::new(comparison));
    }

    pub(super) fn nat_probe_clone(&self) -> Option<NatProbe> {
        self.nat_probe.read().clone()
    }

    pub(super) fn published_nat_probe_arc(&self) -> Option<Arc<NatProbe>> {
        self.published_nat_probe.load_full()
    }

    pub(super) fn set_nat_probe(&self, result: NatProbe, privacy_mode: bool) {
        let published = Some(Arc::new(result.visible(privacy_mode)));
        *self.nat_probe.write() = Some(result);
        self.published_nat_probe.store(published);
    }

    pub(super) fn publish_nat_probe(&self, privacy_mode: bool) {
        let published = self
            .nat_probe
            .read()
            .as_ref()
            .map(|result| Arc::new(result.visible(privacy_mode)));
        self.published_nat_probe.store(published);
    }

    pub(super) fn recovery_note_arc(&self) -> Option<Arc<String>> {
        self.recovery_note.load()
    }

    pub(super) fn set_recovery_note(&self, note: Option<String>) {
        *self.recovery_note.write() = note;
    }

    #[cfg(test)]
    pub(super) fn doctor_generation_value(&self) -> u64 {
        self.doctor_generation.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use crate::model::{Node, Protocol};
    use crate::paths::AppPaths;
    use crate::runtime::health::{ReachabilityCheckStatus, ReachabilityReport, ServiceCheckResult};
    use crate::runtime::reachability::ReachabilityOutcome;
    use crate::service::AppService;
    use crate::settings::HttpLatencyMode;
    use crate::system::nat::NatProbe;
    use crate::util::now_unix;

    fn service() -> (AppService, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::with_paths(AppPaths::from_root(dir.path())).unwrap();
        (service, dir)
    }

    #[test]
    fn privacy_mode_toggle_republishes_masked_shards_without_mutating_model() {
        let (service, _dir) = service();
        let mut gw = Node::new("SavedGateway", Protocol::Socks, "127.0.0.1", 1080);
        gw.id = "mesh-exit-p1".into();
        service
            .commit_model_change(|model| {
                model.nodes.push(gw);
                Ok(true)
            })
            .unwrap();

        let mut report = ReachabilityReport {
            checked_at: now_unix(),
            egress_region: Some("JP".into()),
            ..Default::default()
        };
        report.netflix =
            ServiceCheckResult::new(ReachabilityCheckStatus::Pass).with_region(Some("JP".into()));
        service.record_reachability_outcome(
            "mesh-exit-p1",
            &ReachabilityOutcome {
                egress_ip: Some("198.51.100.42".into()),
                report,
                bytes_used: 0,
                trace_rtt_ms: None,
                latency_ms: Some(120),
                latency_mode: HttpLatencyMode::Unified,
                from_cache: false,
                diagnostic: None,
                reached_target: true,
            },
        );
        service.inner.diagnostics.set_nat_probe(
            NatProbe {
                responding_servers: 2,
                classification: "FullCone".into(),
                mapped_addresses: vec![IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9))],
            },
            service.settings().privacy_mode,
        );

        service.edit_settings(|s| s.privacy_mode = true);
        let masked = service.snapshot();
        assert_eq!(
            masked.model.node("mesh-exit-p1").unwrap().name,
            "SavedGateway"
        );
        let masked_health = masked.node_health.get("mesh-exit-p1").unwrap();
        let masked_reach = masked_health.reachability.as_ref().unwrap();
        assert!(masked_reach.egress_region.is_none());
        assert!(masked_reach.netflix.region.is_none());
        assert!(
            masked
                .nat_probe
                .as_ref()
                .unwrap()
                .mapped_addresses
                .is_empty()
        );

        service.edit_settings(|s| s.privacy_mode = false);
        let unmasked = service.snapshot();
        assert_eq!(
            unmasked.model.node("mesh-exit-p1").unwrap().name,
            "SavedGateway"
        );
        let unmasked_reach = unmasked
            .node_health
            .get("mesh-exit-p1")
            .unwrap()
            .reachability
            .as_ref()
            .unwrap();
        assert_eq!(unmasked_reach.egress_region.as_deref(), Some("JP"));
        assert_eq!(unmasked_reach.netflix.region.as_deref(), Some("JP"));
        assert_eq!(
            unmasked.nat_probe.as_ref().unwrap().mapped_addresses,
            vec![IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9))]
        );
    }
}
