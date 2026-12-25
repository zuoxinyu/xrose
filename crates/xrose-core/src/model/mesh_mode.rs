//! Host traffic intent, independent from proxy-group selections and mesh membership.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeshDnsMode {
    #[default]
    Exit,
    Custom,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeshExitTarget {
    pub profile_id: String,
    pub peer_id: String,
    pub provider: crate::mesh::MeshProvider,
    pub name: String,
    pub address: String,
    pub gateway_id: String,
}

fn same_ip_address(left: &str, right: &str) -> bool {
    if left.is_empty() || right.is_empty() {
        return false;
    }
    if left == right {
        return true;
    }
    match (
        left.parse::<std::net::IpAddr>(),
        right.parse::<std::net::IpAddr>(),
    ) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

impl MeshExitTarget {
    /// Returns true when `peer` in `profile_id` represents this saved exit target.
    /// EasyTier assigns an ephemeral runtime `u32` peer ID on each peer restart, so
    /// EasyTier targets also match by stable virtual address within the same profile.
    pub fn matches_peer(
        &self,
        profile_id: &str,
        provider: crate::mesh::MeshProvider,
        peer: &crate::mesh::MeshPeer,
    ) -> bool {
        if self.profile_id != profile_id {
            return false;
        }
        if !self.peer_id.is_empty() && !peer.id.is_empty() && self.peer_id == peer.id {
            return true;
        }
        self.provider == crate::mesh::MeshProvider::EasyTier
            && provider == crate::mesh::MeshProvider::EasyTier
            && peer
                .addresses
                .iter()
                .any(|addr| same_ip_address(&self.address, addr))
    }

    /// Returns true when an exit choice identified by `(profile_id, provider, peer_id, address)`
    /// represents this saved exit target.
    pub fn matches_exit(
        &self,
        profile_id: &str,
        provider: crate::mesh::MeshProvider,
        peer_id: &str,
        address: std::net::IpAddr,
    ) -> bool {
        if self.profile_id != profile_id {
            return false;
        }
        if !self.peer_id.is_empty() && !peer_id.is_empty() && self.peer_id == peer_id {
            return true;
        }
        self.provider == crate::mesh::MeshProvider::EasyTier
            && provider == crate::mesh::MeshProvider::EasyTier
            && same_ip_address(&self.address, &address.to_string())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MeshModeConfig {
    pub target: Option<MeshExitTarget>,
    pub dns: MeshDnsMode,
    pub allow_lan: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::{MeshPeer, MeshProvider};

    #[test]
    fn old_profiles_do_not_enable_system_takeover() {
        let model: super::super::AppModel = serde_json::from_value(serde_json::json!({
            "nodes": [], "groups": [], "routing": {}, "dns": {}
        }))
        .unwrap();
        assert_eq!(model.work_mode, super::super::WorkMode::Direct);
        assert_eq!(model.mesh_mode, MeshModeConfig::default());
    }

    #[test]
    fn easytier_target_matches_peer_after_ephemeral_peer_id_rotation() {
        let target = MeshExitTarget {
            profile_id: "net-a".into(),
            peer_id: "1001".into(),
            provider: MeshProvider::EasyTier,
            name: "office-exit".into(),
            address: "192.0.2.8".into(),
            gateway_id: "mesh-exit-net-a".into(),
        };
        let rotated = MeshPeer {
            id: "9009".into(),
            name: "office-exit".into(),
            addresses: vec!["192.0.2.8".into()],
            online: true,
            offers_exit: true,
            ..Default::default()
        };
        let other = MeshPeer {
            id: "9010".into(),
            name: "branch-exit".into(),
            addresses: vec!["192.0.2.9".into()],
            online: true,
            offers_exit: true,
            ..Default::default()
        };
        assert!(target.matches_peer("net-a", MeshProvider::EasyTier, &rotated));
        assert!(target.matches_exit(
            "net-a",
            MeshProvider::EasyTier,
            "9009",
            "192.0.2.8".parse().unwrap()
        ));
        assert!(!target.matches_peer("net-b", MeshProvider::EasyTier, &rotated));
        assert!(!target.matches_peer("net-a", MeshProvider::EasyTier, &other));

        let ts_target = MeshExitTarget {
            provider: MeshProvider::Tailscale,
            ..target
        };
        assert!(!ts_target.matches_peer("net-a", MeshProvider::Tailscale, &rotated));
    }
}
