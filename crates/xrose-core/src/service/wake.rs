//! Gate recovery on a stable local uplink, without testing Internet reachability.

#[cfg(any(windows, test))]
use std::{
    net::IpAddr,
    time::{Duration, Instant},
};

#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct WakeStatus {
    pub(super) recovering: bool,
    pub(super) resumed: bool,
    pub(super) settled: bool,
}

#[cfg(not(windows))]
pub(super) struct WakeMonitor;

#[cfg(not(windows))]
impl WakeMonitor {
    pub(super) fn new() -> Self {
        Self
    }

    pub(super) async fn poll(&mut self) -> WakeStatus {
        WakeStatus::default()
    }
}

#[cfg(any(windows, test))]
const STABLE: Duration = Duration::from_secs(3);
#[cfg(any(windows, test))]
const MAX_WAIT: Duration = Duration::from_secs(15);

// An independent timer keeps advancing during long awaits in the service monitor.
// Both the timer and poll observe it, so their order after S0 idle does not matter.
#[cfg(any(windows, test))]
struct Heartbeat {
    last: Instant,
    missed: bool,
}

#[cfg(any(windows, test))]
impl Heartbeat {
    fn beat(&mut self, now: Instant) {
        self.missed |= now.duration_since(self.last) >= Duration::from_secs(12);
        self.last = now;
    }

    fn poll(&mut self, now: Instant) -> bool {
        self.beat(now);
        std::mem::take(&mut self.missed)
    }
}

#[cfg(any(windows, test))]
type Routes = Vec<(u64, IpAddr)>;

#[cfg(any(windows, test))]
#[derive(Default)]
struct Recovery {
    routes: Option<Routes>,
    last_resume: Option<Instant>,
    started: Option<Instant>,
    stable_since: Option<Instant>,
}

#[cfg(any(windows, test))]
impl Recovery {
    fn sample(&mut self, now: Instant, wake: bool, routes: Option<Routes>) -> WakeStatus {
        // Automatic and interactive resume notifications can describe the same wake.
        let resumed = wake
            && self
                .last_resume
                .is_none_or(|t| now.duration_since(t) >= STABLE);
        if resumed {
            self.last_resume = Some(now);
            self.started = Some(now);
            self.stable_since = None;
        }
        // A failed query is not evidence that the physical default was removed.
        let available = routes.as_ref().is_some_and(|r| !r.is_empty());
        if let Some(routes) = routes {
            if self.routes.as_ref().is_some_and(|old| old != &routes) {
                self.started.get_or_insert(now);
                self.stable_since = None;
            }
            self.routes = Some(routes);
        }
        let Some(started) = self.started else {
            return WakeStatus::default();
        };
        if available {
            self.stable_since.get_or_insert(now);
        } else {
            self.stable_since = None;
        }
        // Local-only meshes need no default route. Churn must not extend this bound.
        let settled = now.duration_since(started) >= MAX_WAIT
            || self
                .stable_since
                .is_some_and(|t| now.duration_since(t) >= STABLE);
        if settled {
            self.started = None;
            self.stable_since = None;
        }
        WakeStatus {
            recovering: !settled,
            resumed,
            settled,
        }
    }
}

#[cfg(windows)]
pub(super) struct WakeMonitor {
    notifications: windows::Notifications,
    heartbeat: std::sync::Arc<parking_lot::Mutex<Heartbeat>>,
    _timer: tokio_util::task::AbortOnDropHandle<()>,
    recovery: Recovery,
    next_scan: Instant,
    pending: Option<tokio::task::JoinHandle<Option<Routes>>>,
}

#[cfg(windows)]
impl WakeMonitor {
    pub(super) fn new() -> Self {
        let now = Instant::now();
        let heartbeat = std::sync::Arc::new(parking_lot::Mutex::new(Heartbeat {
            last: now,
            missed: false,
        }));
        let clock = heartbeat.clone();
        let timer = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(3)).await;
                clock.lock().beat(Instant::now());
            }
        });
        Self {
            notifications: windows::Notifications::new(),
            heartbeat,
            _timer: tokio_util::task::AbortOnDropHandle::new(timer),
            recovery: Recovery::default(),
            next_scan: now,
            pending: None,
        }
    }

    pub(super) async fn poll(&mut self) -> WakeStatus {
        let (resume, changed) = self.notifications.poll();
        let gap = self.heartbeat.lock().poll(Instant::now());
        let wake = resume || gap;
        if !wake && !changed && self.recovery.started.is_none() && Instant::now() < self.next_scan {
            return WakeStatus::default();
        }
        let routes = self.snapshot().await;
        let now = Instant::now();
        self.next_scan = now
            + if routes.is_some() {
                self.notifications.scan_interval()
            } else {
                Duration::from_secs(2)
            };
        self.recovery.sample(now, wake, routes)
    }

    async fn snapshot(&mut self) -> Option<Routes> {
        // Never stack blocking IP Helper calls after a timeout, or reuse a stale result.
        if self
            .pending
            .as_ref()
            .is_some_and(|task| !task.is_finished())
        {
            return None;
        }
        self.pending = None;
        let mut task = tokio::task::spawn_blocking(windows::physical_defaults);
        match tokio::time::timeout(Duration::from_millis(250), &mut task).await {
            Ok(result) => result.ok().flatten(),
            Err(_) => {
                self.pending = Some(task);
                None
            }
        }
    }
}

#[cfg(windows)]
mod windows {
    use super::{Duration, IpAddr, Routes};
    use std::{
        ffi::c_void,
        ptr,
        sync::atomic::{AtomicU64, Ordering},
    };
    use windows_sys::Win32::{
        Foundation::NO_ERROR,
        NetworkManagement::{IpHelper::*, Ndis::IfOperStatusUp},
        Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC},
        System::Power::{
            DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, PowerRegisterSuspendResumeNotification,
            PowerUnregisterSuspendResumeNotification,
        },
        UI::WindowsAndMessaging::{
            DEVICE_NOTIFY_CALLBACK, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMECRITICAL,
            PBT_APMRESUMESUSPEND,
        },
    };

    // No callback points into a monitor: queued notifications are safe during teardown.
    static RESUMES: AtomicU64 = AtomicU64::new(0);
    static CHANGES: AtomicU64 = AtomicU64::new(0);

    unsafe extern "system" fn power(_: *const c_void, event: u32, _: *const c_void) -> u32 {
        if matches!(
            event,
            PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND | PBT_APMRESUMECRITICAL
        ) {
            RESUMES.fetch_add(1, Ordering::Relaxed);
        }
        NO_ERROR
    }

    unsafe extern "system" fn route(
        _: *const c_void,
        row: *const MIB_IPFORWARD_ROW2,
        _: MIB_NOTIFICATION_TYPE,
    ) {
        // The OS retains ownership of the row for the duration of this callback.
        if unsafe { row.as_ref() }.is_some_and(|r| r.DestinationPrefix.PrefixLength == 0) {
            CHANGES.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) struct Notifications {
        power: isize,
        route: isize,
        resumes: u64,
        changes: u64,
    }

    impl Notifications {
        pub(super) fn new() -> Self {
            let mut this = Self {
                power: 0,
                route: 0,
                resumes: RESUMES.load(Ordering::Relaxed),
                changes: CHANGES.load(Ordering::Relaxed),
            };
            let mut subscription = DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
                Callback: Some(power),
                Context: ptr::null_mut(),
            };
            let mut handle = ptr::null_mut();
            // The registration copies the callback and null context; no window is required.
            unsafe {
                if PowerRegisterSuspendResumeNotification(
                    DEVICE_NOTIFY_CALLBACK,
                    ptr::from_mut(&mut subscription).cast(),
                    &mut handle,
                ) == NO_ERROR
                {
                    this.power = handle as isize;
                }
                if NotifyRouteChange2(AF_UNSPEC, Some(route), ptr::null(), 0, &mut handle)
                    == NO_ERROR
                {
                    this.route = handle as isize;
                }
            }
            this
        }

        pub(super) fn poll(&mut self) -> (bool, bool) {
            let resumes = RESUMES.load(Ordering::Relaxed);
            let changes = CHANGES.load(Ordering::Relaxed);
            let result = (resumes != self.resumes, changes != self.changes);
            self.resumes = resumes;
            self.changes = changes;
            result
        }

        pub(super) fn scan_interval(&self) -> Duration {
            Duration::from_secs(if self.route == 0 { 5 } else { 60 })
        }
    }

    impl Drop for Notifications {
        fn drop(&mut self) {
            // Handles are owned only by this registry and released outside callbacks.
            unsafe {
                if self.route != 0 {
                    CancelMibChangeNotify2(self.route as *mut c_void);
                }
                if self.power != 0 {
                    PowerUnregisterSuspendResumeNotification(self.power);
                }
            }
        }
    }

    pub(super) fn physical_defaults() -> Option<Routes> {
        let mut table = ptr::null_mut();
        if unsafe { GetIpForwardTable2(AF_UNSPEC, &mut table) } != NO_ERROR || table.is_null() {
            return None;
        }
        // The table owns NumEntries trailing rows; release it even on adapter churn.
        let rows = unsafe {
            std::slice::from_raw_parts(
                ptr::addr_of!((*table).Table).cast::<MIB_IPFORWARD_ROW2>(),
                (*table).NumEntries as usize,
            )
        };
        let result = collect_defaults(rows);
        unsafe { FreeMibTable(table.cast()) };
        result
    }

    fn collect_defaults(rows: &[MIB_IPFORWARD_ROW2]) -> Option<Routes> {
        let mut routes = Vec::new();
        for row in rows
            .iter()
            .filter(|r| r.DestinationPrefix.PrefixLength == 0)
        {
            // The LUID is the input; all other fields are output from IP Helper.
            let mut adapter: MIB_IF_ROW2 = unsafe { std::mem::zeroed() };
            adapter.InterfaceLuid = row.InterfaceLuid;
            if unsafe { GetIfEntry2Ex(MibIfEntryNormalWithoutStatistics, &mut adapter) } != NO_ERROR
            {
                return None;
            }
            // HardwareInterface is bit 0. Wintun/mesh routes must never rearm recovery.
            if adapter.InterfaceAndOperStatusFlags._bitfield & 1 == 0
                || matches!(
                    adapter.Type,
                    IF_TYPE_PROP_VIRTUAL | IF_TYPE_TUNNEL | IF_TYPE_SOFTWARE_LOOPBACK
                )
                || adapter.OperStatus != IfOperStatusUp
            {
                continue;
            }
            // The family selects the initialized arm of SOCKADDR_INET.
            let gateway: IpAddr = unsafe {
                match row.NextHop.si_family {
                    AF_INET => row.NextHop.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes().into(),
                    AF_INET6 => row.NextHop.Ipv6.sin6_addr.u.Byte.into(),
                    _ => continue,
                }
            };
            routes.push((unsafe { row.InterfaceLuid.Value }, gateway));
        }
        routes.sort_unstable();
        routes.dedup();
        Some(routes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn routes(index: u64) -> Option<Routes> {
        Some(vec![(index, std::net::Ipv4Addr::UNSPECIFIED.into())])
    }

    #[test]
    fn slow_monitor_is_not_sleep_and_a_gap_is_consumed_once() {
        let start = Instant::now();
        let mut heartbeat = Heartbeat {
            last: start,
            missed: false,
        };
        for tick in 1..=30 {
            heartbeat.beat(start + Duration::from_secs(3 * tick));
        }
        assert!(!heartbeat.poll(start + Duration::from_secs(91)));
        // The timer may run before or after the next service poll.
        heartbeat.beat(start + Duration::from_secs(121));
        assert!(heartbeat.poll(start + Duration::from_secs(122)));
        assert!(!heartbeat.poll(start + Duration::from_secs(123)));
        assert!(heartbeat.poll(start + Duration::from_secs(240)));
        assert!(!heartbeat.poll(start + Duration::from_secs(241)));
    }

    #[test]
    fn resume_edges_are_coalesced_and_route_changes_restart_debounce() {
        let mut state = Recovery::default();
        let t = Instant::now();
        let at = |s| t + Duration::from_secs(s);
        assert_eq!(state.sample(t, false, routes(1)), WakeStatus::default());
        let first = state.sample(at(1), true, routes(1));
        assert!(first.recovering && first.resumed && !first.settled);
        assert!(!state.sample(at(2), true, routes(1)).resumed);
        assert!(state.sample(at(3), false, routes(2)).recovering);
        assert!(state.sample(at(5), false, routes(2)).recovering);
        let ready = state.sample(at(6), false, routes(2));
        assert!(ready.settled && !ready.recovering && !ready.resumed);
        assert_eq!(state.sample(at(7), false, routes(2)), WakeStatus::default());
    }

    #[test]
    fn physical_changes_alone_recover_and_failed_reads_do_not_confirm_stability() {
        let mut state = Recovery::default();
        let t = Instant::now();
        let at = |s| t + Duration::from_secs(s);
        state.sample(t, false, routes(1));
        assert_eq!(state.sample(at(1), false, None), WakeStatus::default());
        // A notification with unchanged physical routes (e.g. a new TUN) is harmless.
        assert_eq!(state.sample(at(2), false, routes(1)), WakeStatus::default());
        let changed = state.sample(at(3), false, routes(2));
        assert!(changed.recovering && !changed.resumed);
        assert!(state.sample(at(6), false, None).recovering);
        assert!(state.sample(at(7), false, routes(2)).recovering);
        assert!(state.sample(at(10), false, routes(2)).settled);
    }

    #[test]
    fn wake_restarts_an_expired_offline_window_even_on_the_same_uplink() {
        let mut state = Recovery::default();
        let t = Instant::now();
        state.sample(t, false, routes(1));
        assert!(state.sample(t + STABLE, false, Some(vec![])).recovering);
        let wake = t + Duration::from_secs(90);
        let status = state.sample(wake, true, routes(1));
        assert!(status.resumed && status.recovering && !status.settled);
        assert!(state.sample(wake + STABLE, false, routes(1)).settled);
    }

    #[test]
    fn missing_or_flapping_defaults_do_not_block_local_mesh_forever() {
        let t = Instant::now();
        for initial in [None, Some(Vec::new()), routes(1)] {
            let mut state = Recovery::default();
            assert!(state.sample(t, true, initial.clone()).recovering);
            for sec in 1..MAX_WAIT.as_secs() {
                let next = if initial == routes(1) {
                    routes(sec + 1)
                } else {
                    initial.clone()
                };
                assert!(
                    state
                        .sample(t + Duration::from_secs(sec), false, next)
                        .recovering
                );
            }
            let done = state.sample(t + MAX_WAIT, false, initial);
            assert!(done.settled && !done.recovering);
        }
    }
}
