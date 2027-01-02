//! Host network interface inspection and macOS primary-uplink detection.

/// Validates a user-provided network interface name across Unix (`en0`, `ppp0`,
/// `eth0`) and Windows (`Wi-Fi`, `Ethernet 2`).
pub fn is_valid_interface_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty() && trimmed.len() <= 128 && !trimmed.chars().any(char::is_control)
}

/// Returns `true` for virtual/loopback/tunnel interface names that must never
/// be automatically selected as a core's outbound uplink.
#[cfg(any(target_os = "macos", test))]
fn is_excluded_auto_interface(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.is_empty()
        || lower == "lo"
        || lower.starts_with("lo") && lower[2..].chars().all(|c| c.is_ascii_digit())
        || lower.starts_with("utun")
        || lower.starts_with("tun")
        || lower.starts_with("tap")
        || lower.starts_with("xrose-")
        || lower.starts_with("ts-")
        || lower.starts_with("et-")
        || lower.starts_with("gif")
        || lower.starts_with("stf")
        || lower.starts_with("awdl")
        || lower.starts_with("llw")
        || lower.starts_with("anpi")
}

/// Returns `true` when `name` is a PPP / point-to-point dial-up interface that
/// sing-box's Darwin `auto_detect_interface` cannot automatically bind.
#[cfg(any(target_os = "macos", test))]
fn is_ppp_interface_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.starts_with("ppp") && lower[3..].chars().all(|c| c.is_ascii_digit()) && lower.len() > 3
}

/// Decides whether `primary` should override `auto_detect_interface: true` with
/// an explicit `default_interface` binding.
#[cfg(any(target_os = "macos", test))]
fn should_override_auto_detect(primary: &str, point_to_point: bool, tun_or_loopback: bool) -> bool {
    let primary = primary.trim();
    if primary.is_empty() || tun_or_loopback || is_excluded_auto_interface(primary) {
        return false;
    }
    is_ppp_interface_name(primary) || point_to_point
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ptr;

    use dispatch2::{DispatchQueue, DispatchRetained};
    use system_configuration::{
        core_foundation::{
            array::CFArray,
            base::{CFType, CFTypeRef, TCFType},
            dictionary::CFDictionary,
            string::CFString,
        },
        dynamic_store::{SCDynamicStore, SCDynamicStoreBuilder, SCDynamicStoreCallBackContext},
        sys::dynamic_store::SCDynamicStoreSetDispatchQueue,
    };

    fn dict_string(dict: &CFDictionary, key: &str) -> Option<String> {
        let cf_key = CFString::from(key);
        let raw = dict.find(cf_key.as_CFTypeRef())?;
        let value = unsafe { CFType::wrap_under_get_rule(*raw as CFTypeRef) };
        value
            .downcast::<CFString>()
            .map(|s| s.to_string())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }

    fn read_global_field(store: &SCDynamicStore, field: &str) -> Option<String> {
        for key in ["State:/Network/Global/IPv4", "State:/Network/Global/IPv6"] {
            if let Some(dict) = store
                .get(key)
                .and_then(|v| v.downcast_into::<CFDictionary>())
                && let Some(value) = dict_string(&dict, field)
            {
                return Some(value);
            }
        }
        None
    }

    pub(super) fn primary_interface_from_store(store: &SCDynamicStore) -> Option<String> {
        read_global_field(store, "PrimaryInterface")
    }

    pub(super) fn primary_interface() -> Option<String> {
        let store = SCDynamicStoreBuilder::new("Xrose.PrimaryInterface").build()?;
        primary_interface_from_store(&store)
    }

    pub(super) fn primary_service_name() -> Option<String> {
        let store = SCDynamicStoreBuilder::new("Xrose.PrimaryService").build()?;
        let service_id = read_global_field(&store, "PrimaryService")?;
        let setup_key = format!("Setup:/Network/Service/{service_id}");
        let dict = store
            .get(setup_key.as_str())
            .and_then(|v| v.downcast_into::<CFDictionary>())?;
        dict_string(&dict, "UserDefinedName")
    }

    pub(super) fn auto_fallback_default_interface_with(primary: Option<String>) -> Option<String> {
        let primary = primary?;
        let iface = netdev::get_interfaces()
            .into_iter()
            .find(|i| i.name == primary);
        let (point_to_point, tun_or_loopback) = match iface {
            Some(ref info) => (
                info.is_point_to_point(),
                info.is_tun() || info.is_loopback(),
            ),
            None => (false, false),
        };
        super::should_override_auto_detect(&primary, point_to_point, tun_or_loopback)
            .then_some(primary)
    }

    pub(super) fn auto_fallback_default_interface() -> Option<String> {
        auto_fallback_default_interface_with(primary_interface())
    }

    pub(crate) struct UplinkObserver {
        store: SCDynamicStore,
    }

    impl Drop for UplinkObserver {
        fn drop(&mut self) {
            unsafe {
                SCDynamicStoreSetDispatchQueue(self.store.as_concrete_TypeRef(), ptr::null_mut());
            }
        }
    }

    struct CallbackState {
        last_fallback: parking_lot::Mutex<Option<String>>,
        on_change: Box<dyn Fn(Option<String>) + Send + Sync>,
    }

    pub(crate) fn subscribe_auto_fallback_changes(
        on_change: impl Fn(Option<String>) + Send + Sync + 'static,
    ) -> Option<UplinkObserver> {
        let initial = auto_fallback_default_interface();
        let state = std::sync::Arc::new(CallbackState {
            last_fallback: parking_lot::Mutex::new(initial),
            on_change: Box::new(on_change),
        });
        let store = SCDynamicStoreBuilder::new("Xrose.UplinkMonitor")
            .callback_context(SCDynamicStoreCallBackContext {
                info: state,
                callout: |store, _, state| {
                    let current =
                        auto_fallback_default_interface_with(primary_interface_from_store(&store));
                    let changed = {
                        let mut last = state.last_fallback.lock();
                        if *last != current {
                            *last = current.clone();
                            true
                        } else {
                            false
                        }
                    };
                    if changed {
                        (state.on_change)(current);
                    }
                },
            })
            .build()?;
        let keys = CFArray::from_CFTypes(&[
            CFString::from("State:/Network/Global/IPv4"),
            CFString::from("State:/Network/Global/IPv6"),
        ]);
        if !store.set_notification_keys(&keys, &CFArray::<CFString>::from_CFTypes(&[])) {
            return None;
        }
        let queue = DispatchQueue::new("Xrose.UplinkMonitor", None);
        let ok = unsafe {
            SCDynamicStoreSetDispatchQueue(
                store.as_concrete_TypeRef(),
                DispatchRetained::as_ptr(&queue).as_ptr().cast(),
            )
        };
        if ok == 0 {
            return None;
        }
        Some(UplinkObserver { store })
    }
}

/// Returns the macOS `SCDynamicStore` `PrimaryInterface` (e.g. `en0`, `ppp0`)
/// when available.
#[cfg(target_os = "macos")]
pub fn primary_interface() -> Option<String> {
    macos::primary_interface()
}

/// Returns the macOS `UserDefinedName` of the current `PrimaryService` (e.g.
/// `Wi-Fi`, `PPPoE`) from `SCDynamicStore`.
#[cfg(target_os = "macos")]
pub fn primary_service_name() -> Option<String> {
    macos::primary_service_name()
}

/// When the host's primary internet uplink is a point-to-point interface (such
/// as macOS PPPoE `ppp0`) that sing-box's `auto_detect_interface` cannot
/// select reliably, returns that interface name so adapters can bind it
/// explicitly. Returns `None` for ordinary broadcast interfaces.
pub fn auto_fallback_default_interface() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        macos::auto_fallback_default_interface()
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Observes macOS `PrimaryInterface` transitions involving point-to-point
/// uplinks (e.g. `en0` <-> `ppp0` or `ppp0` <-> `ppp1`) and invokes `on_change`
/// only when the effective fallback interface changes.
#[cfg(target_os = "macos")]
pub(crate) fn subscribe_auto_fallback_changes(
    on_change: impl Fn(Option<String>) + Send + Sync + 'static,
) -> Option<impl Drop> {
    macos::subscribe_auto_fallback_changes(on_change)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interface_name_validation_accepts_unix_and_windows_names() {
        for valid in ["ppp0", "en0", "eth0", "Wi-Fi", "USB 10/100/1000 LAN"] {
            assert!(is_valid_interface_name(valid), "{valid}");
        }
        for invalid in ["", "   ", "bad\nname", "bad\0name"] {
            assert!(!is_valid_interface_name(invalid), "{invalid:?}");
        }
        assert!(!is_valid_interface_name(&"a".repeat(129)));
    }

    #[test]
    fn auto_override_triggers_for_ppp_and_non_tun_point_to_point_only() {
        assert!(should_override_auto_detect("ppp0", true, false));
        assert!(should_override_auto_detect("ppp1", false, false));
        assert!(should_override_auto_detect("pdp_ip0", true, false));
        assert!(!should_override_auto_detect("en0", false, false));
        assert!(!should_override_auto_detect("en7", false, false));
        assert!(!should_override_auto_detect("utun3", true, false));
        assert!(!should_override_auto_detect("utun3", true, true));
        assert!(!should_override_auto_detect("tun0", true, true));
        assert!(!should_override_auto_detect("lo0", true, true));
        assert!(!should_override_auto_detect("xrose-tun", true, false));
        assert!(!should_override_auto_detect("awdl0", true, false));
        assert!(!should_override_auto_detect("", true, false));
    }
}
