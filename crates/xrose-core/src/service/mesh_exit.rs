//! Selecting an advertised mesh exit from a manual proxy group or route action.
use super::{AppService, ConfigSubdomain, OpKind, ToastLevel};
use crate::{
    Error, Result,
    mesh::{MeshPhase, MeshProfile, MeshSecret},
    model::{AppModel, RouteAction, RouteActionKind, inbound::effective_inbounds},
    settings::Settings,
};
use std::{
    collections::HashSet,
    net::{IpAddr, Ipv4Addr, TcpListener},
};

pub(super) struct PreparedMeshRoute {
    old_profile: MeshProfile,
    next_profile: MeshProfile,
    peer_id: String,
    exit_name: String,
}

impl AppService {
    /// Validates and provisions a `RouteActionKind::Mesh` action against the
    /// active model and saved mesh profiles. Automatically binds `exit_node`
    /// and allocates a loopback `outbound_port` + secret when needed, while
    /// enforcing the single-exit-per-network constraint across enabled rules.
    pub(super) fn prepare_mesh_route_for_model(
        &self,
        model: &mut AppModel,
        skip_rule_id: Option<&str>,
        action: &mut RouteAction,
    ) -> Result<Option<PreparedMeshRoute>> {
        if action.kind != RouteActionKind::Mesh {
            action.mesh_exit = None;
            return Ok(None);
        }
        action.group = None;
        let target = action
            .mesh_exit
            .as_mut()
            .ok_or_else(|| Error::config("请选择一个组网出口设备"))?;
        if target.profile_id.trim().is_empty() {
            return Err(Error::config("请选择有效的组网出口"));
        }
        target.gateway_id = format!("mesh-exit-{}", target.profile_id);

        let old = self
            .inner
            .mesh
            .controller()
            .profile(&target.profile_id)
            .map_err(|_| Error::config("所选组网配置不存在，请重新选择"))?;
        if old.advertise_exit_node {
            return Err(Error::config("同一组网不能同时发布本机出口并使用远端出口"));
        }

        let snapshot = self.inner.mesh.controller().snapshot();
        if let Some((profile, peer, address)) = snapshot.exits().find(|(p, peer, addr)| {
            p.id == target.profile_id
                && (peer.id == target.peer_id
                    || (!target.address.is_empty() && addr.to_string() == target.address))
        }) {
            target.peer_id = peer.id.clone();
            target.provider = profile.provider;
            target.address = address.to_string();
            if !peer.name.is_empty() {
                target.name = peer.name.clone();
            }
        }
        target
            .address
            .trim()
            .parse::<IpAddr>()
            .map_err(|_| Error::config("所选组网出口缺少有效虚拟地址"))?;
        if target.name.trim().is_empty() {
            target.name = old.name.clone();
        }

        for existing in model.routing.effective_rules() {
            if skip_rule_id.is_some_and(|id| existing.id == id) {
                continue;
            }
            if existing.action.kind == RouteActionKind::Mesh
                && let Some(other) = existing.action.mesh_exit.as_ref()
                && other.profile_id == target.profile_id
                && other.address != target.address
            {
                return Err(Error::config(format!(
                    "组网“{}”同时只能绑定一个分流出口（规则“{}”已使用 {}）；请先修改或停用冲突规则",
                    old.name, existing.name, other.name
                )));
            }
        }
        if model.routing.final_action.kind == RouteActionKind::Mesh
            && let Some(other) = model.routing.final_action.mesh_exit.as_ref()
            && other.profile_id == target.profile_id
            && other.address != target.address
        {
            return Err(Error::config(format!(
                "组网“{}”同时只能绑定一个分流出口（默认动作已使用 {}）；请先修改冲突配置",
                old.name, other.name
            )));
        }

        let needs_profile_update = old.exit_node != target.address
            || old.outbound_port == 0
            || old.outbound_secret.0.is_empty();
        if needs_profile_update {
            let mut next = old.clone();
            next.exit_node = target.address.clone();
            if next.outbound_port == 0 {
                next.outbound_port = available_port(model, &self.settings(), &snapshot.profiles)?;
            }
            if next.outbound_secret.0.is_empty() {
                next.outbound_secret = MeshSecret(uuid::Uuid::new_v4().simple().to_string());
            }
            next.validate()?;
            self.inner
                .mesh
                .controller()
                .save_exit_binding(next.clone())?;
            crate::mesh::controller::upsert_outbound_without_groups(
                model,
                crate::mesh::controller::outbound_node(&next),
            );
            Ok(Some(PreparedMeshRoute {
                old_profile: old,
                next_profile: next,
                peer_id: target.peer_id.clone(),
                exit_name: target.name.clone(),
            }))
        } else {
            crate::mesh::controller::upsert_outbound_without_groups(
                model,
                crate::mesh::controller::outbound_node(&old),
            );
            Ok(None)
        }
    }

    /// Reconnects the affected mesh worker in the background when a `Mesh` rule
    /// updated its `exit_node` or newly allocated its loopback gateway port.
    pub(super) fn apply_prepared_mesh_route(
        &self,
        prepared: Option<PreparedMeshRoute>,
        reload_core_after: bool,
    ) {
        let Some(prepared) = prepared else {
            return;
        };
        self.bump_revisions(&[ConfigSubdomain::Nodes]);
        self.bump_mesh_revision();
        let active = self
            .inner
            .mesh
            .controller()
            .snapshot()
            .networks
            .iter()
            .any(|net| {
                net.profile_id == prepared.next_profile.id
                    && !matches!(net.phase, MeshPhase::Disconnected | MeshPhase::Failed)
            });
        if !active {
            return;
        }
        let Some(op) = self
            .inner
            .shell
            .ops()
            .try_acquire(&[OpKind::Mesh, OpKind::MeshExit])
        else {
            self.toast(
                ToastLevel::Info,
                format!(
                    "规则已保存；组网正在操作中，完成后请重连“{}”以启用分流出口",
                    prepared.next_profile.name
                ),
            );
            return;
        };
        let service = self.clone();
        self.spawn(async move {
            let _op = op;
            let _guard = service.inner.mesh.controller().operation.lock().await;
            let network = service.resource_network();
            let mesh = &service.inner.mesh.controller();
            let provider = prepared.old_profile.provider;
            let peer_id = prepared.peer_id.as_str();
            let result: Result<()> = async {
                mesh.disconnect(provider).await?;
                mesh.start_profile(prepared.next_profile.clone(), &network, Some(peer_id))
                    .await?;
                service.reconcile_mesh().await
            }
            .await;
            match result {
                Ok(()) => {
                    service
                        .inner
                        .probes
                        .remove_latency(&format!("mesh-exit-{}", prepared.next_profile.id));
                    service.refresh_doctor();
                    service.mark_dirty();
                    service.toast(
                        ToastLevel::Success,
                        format!("组网分流出口已就绪：{}", prepared.exit_name),
                    );
                    if service.is_running() && (reload_core_after || service.settings().hot_reload)
                    {
                        service.apply_config_silent();
                    }
                }
                Err(error) => {
                    let _ = mesh.disconnect(provider).await;
                    let _ = mesh.save_exit_binding(prepared.old_profile.clone());
                    let _ = service.save_model_change_domains(&[ConfigSubdomain::Nodes], |model| {
                        let gateway_id = format!("mesh-exit-{}", prepared.old_profile.id);
                        if prepared.old_profile.outbound_port == 0 {
                            model.remove_node(&gateway_id);
                        } else {
                            crate::mesh::controller::upsert_outbound_without_groups(
                                model,
                                crate::mesh::controller::outbound_node(&prepared.old_profile),
                            );
                        }
                        Ok(true)
                    });
                    service.bump_mesh_revision();
                    let _ = mesh
                        .start_profile(prepared.old_profile.clone(), &network, None)
                        .await;
                    let _ = service.reconcile_mesh().await;
                    service.notify(
                        ToastLevel::Error,
                        format!("启用组网分流出口失败，已恢复原连接：{error}"),
                    );
                }
            }
            service.publish_mesh_view();
            drop(_op);
        });
    }

    pub fn select_mesh_exit(&self, profile_id: String, peer_id: String, group_id: String) {
        let Some(op) =
            self.inner
                .shell
                .ops()
                .try_acquire(&[OpKind::Mesh, OpKind::MeshExit, OpKind::Core])
        else {
            return;
        };
        let active_profile = self.active_profile_id();
        let service = self.clone();
        self.spawn(async move {
            let _guard = service.inner.mesh.controller().operation.lock().await;
            let result = service
                .switch_mesh_exit(&profile_id, &peer_id, &group_id, active_profile.as_deref())
                .await;
            service.publish_mesh_view();
            drop(op);
            match result {
                Ok(()) if service.is_running() => service.apply_config_silent(),
                Ok(()) => {}
                Err(error) => service.notify(ToastLevel::Error, error.to_string()),
            }
        });
    }

    async fn switch_mesh_exit(
        &self,
        profile_id: &str,
        peer_id: &str,
        group_id: &str,
        active: Option<&str>,
    ) -> Result<()> {
        let active = active.ok_or_else(|| Error::config("请先选择代理配置"))?;
        let mesh = &self.inner.mesh.controller();
        mesh.refresh().await?;
        let snapshot = mesh.snapshot();
        let old = mesh.profile(profile_id)?;
        let (_, _, address) = snapshot
            .exits()
            .find(|(p, peer, _)| p.id == profile_id && peer.id == peer_id && peer.online)
            .ok_or_else(|| Error::config("出口设备已离线或停止提供出口，请重新选择"))?;
        let model = self.model();
        let node_id = format!("mesh-exit-{profile_id}");
        if !model.can_select_mesh_exit(group_id, &node_id) {
            return Err(Error::config(
                "请启用出口节点，并选择包含该节点的手动出站组",
            ));
        }

        let mut next = old.clone();
        next.exit_node = address.to_string();
        if next.outbound_port == 0 {
            next.outbound_port = available_port(&model, &self.settings(), &snapshot.profiles)?;
        }
        if next.outbound_secret.0.is_empty() {
            next.outbound_secret = MeshSecret(uuid::Uuid::new_v4().simple().to_string());
        }
        next.validate()?;
        let network = self.resource_network();
        mesh.disconnect(old.provider).await?;
        let result = async {
            mesh.start_profile(next.clone(), &network, Some(peer_id))
                .await?;
            self.reconcile_mesh().await?;
            self.commit_joint_config(|cfg| {
                let committed = mesh.commit_exit(next, &cfg.model, group_id, active)?;
                Ok((
                    super::config_store::JointUpdate {
                        model: Some((
                            committed,
                            vec![
                                ConfigSubdomain::Nodes,
                                ConfigSubdomain::Groups,
                                ConfigSubdomain::NodeSelection,
                            ],
                        )),
                        bump_mesh: true,
                        ..Default::default()
                    },
                    (),
                ))
            })
        }
        .await;
        if let Err(error) = result {
            let restore: Result<()> = async {
                mesh.disconnect(old.provider).await?;
                mesh.start_profile(old, &network, None).await?;
                self.reconcile_mesh().await
            }
            .await;
            if let Err(rollback) = restore {
                let _ = self.reconcile_mesh().await;
                return Err(Error::other(format!(
                    "切换出口失败：{error}。恢复原组网失败，请重新连接：{rollback}"
                )));
            }
            return Err(Error::other(format!("切换出口失败，已恢复原组网：{error}")));
        }
        self.inner.probes.remove_latency(&node_id);
        self.inner.probes.remove_download(&node_id);
        self.refresh_doctor();
        self.mark_dirty();
        Ok(())
    }
}

pub(super) fn proxy_ports(model: &AppModel, settings: &Settings) -> HashSet<u16> {
    let mut ports = HashSet::from([
        settings.mixed_port,
        settings.api_port,
        settings.stats_port,
        settings.pac_port,
    ]);
    for inbound in effective_inbounds(model, settings) {
        if let Ok(listeners) = inbound.listen_ports(settings.core) {
            ports.extend(listeners);
        }
    }
    ports
}

pub(super) fn available_port(
    model: &AppModel,
    settings: &Settings,
    profiles: &[crate::mesh::MeshProfileView],
) -> Result<u16> {
    let mut reserved = proxy_ports(model, settings);
    for profile in profiles {
        reserved.insert(profile.outbound_port);
        reserved.extend(profile.port_forwards.iter().map(|rule| rule.listen.port()));
    }
    for _ in 0..16 {
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
            .local_addr()?
            .port();
        if port >= 1024 && !reserved.contains(&port) {
            return Ok(port);
        }
    }
    Err(Error::config(
        "无法分配本地出口端口，请在组网配置中指定端口",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::{CompileContext, CoreAdapter, SingBoxAdapter, XrayAdapter};
    use crate::mesh::MeshProvider;
    use crate::model::{Matchers, MeshExitTarget, Node, Protocol, RouteRule, WorkMode};
    use crate::paths::AppPaths;

    fn mesh_target(
        profile_id: &str,
        peer_id: &str,
        provider: MeshProvider,
        name: &str,
        addr: &str,
    ) -> MeshExitTarget {
        MeshExitTarget {
            profile_id: profile_id.into(),
            peer_id: peer_id.into(),
            provider,
            name: name.into(),
            address: addr.into(),
            gateway_id: format!("mesh-exit-{profile_id}"),
        }
    }

    #[test]
    fn mesh_route_action_provisions_gateway_enforces_single_exit_and_compiles() {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::with_paths(AppPaths::from_root(dir.path())).unwrap();
        let mut node = Node::new("HK", Protocol::Socks, "hk.example.com", 1080);
        node.id = "n-hk".into();
        service.with_model_for_test(|model| {
            model.add_nodes([node]);
        });

        let ts_profile = MeshProfile {
            id: "11111111-1111-4111-8111-111111111111".into(),
            name: "家庭网络".into(),
            provider: MeshProvider::Tailscale,
            hostname: "home-win".into(),
            ..Default::default()
        };
        let ts_id = service.save_mesh_profile(ts_profile).unwrap();

        let et_profile = MeshProfile {
            id: "22222222-2222-4222-8222-222222222222".into(),
            name: "工作室组网".into(),
            provider: MeshProvider::EasyTier,
            hostname: "home-win".into(),
            network_name: "demo-mesh".into(),
            network_secret: MeshSecret("demo-secret".into()),
            peers: vec!["tcp://192.0.2.1:11010".into()],
            ..Default::default()
        };
        let et_id = service.save_mesh_profile(et_profile).unwrap();

        let office_a = mesh_target(
            &ts_id,
            "peer-a",
            MeshProvider::Tailscale,
            "office-pc",
            "100.64.0.11",
        );
        let office_b = mesh_target(
            &ts_id,
            "peer-b",
            MeshProvider::Tailscale,
            "lab-pc",
            "100.64.0.12",
        );
        let studio = mesh_target(
            &et_id,
            "peer-s",
            MeshProvider::EasyTier,
            "studio-mac",
            "10.144.0.11",
        );

        // 1) First Mesh rule auto-provisions exit_node + outbound_port + gateway node
        // without auto-joining proxy/auto outbound groups.
        let mut m1 = Matchers::default();
        m1.domain_suffixes = vec!["git.example.com".into()];
        let r1 = RouteRule::new("公司 Git", m1, RouteAction::mesh_via(office_a.clone()));
        let r1_id = r1.id.clone();
        service.upsert_rule_in_group(r1, None).unwrap();

        let saved_ts = service.inner.mesh.controller().profile(&ts_id).unwrap();
        assert_eq!(saved_ts.exit_node, "100.64.0.11");
        assert!(saved_ts.outbound_port >= 1024);
        assert!(!saved_ts.outbound_secret.0.is_empty());
        let first_port = saved_ts.outbound_port;

        let model = service.model();
        let gw_id = format!("mesh-exit-{ts_id}");
        let gw = model.node(&gw_id).expect("gateway node installed");
        assert_eq!(gw.port, first_port);
        assert!(
            model.groups.iter().all(|g| !g.members.contains(&gw_id)),
            "auto-provisioned mesh route gateway must not join proxy/auto groups"
        );

        // 2) Second rule targeting the SAME peer on the SAME mesh succeeds and keeps the same port.
        let mut m2 = Matchers::default();
        m2.domain_suffixes = vec!["wiki.example.com".into()];
        let r2 = RouteRule::new("公司 Wiki", m2, RouteAction::mesh_via(office_a.clone()));
        let r2_id = r2.id.clone();
        service.upsert_rule_in_group(r2, None).unwrap();
        assert_eq!(
            service
                .inner
                .mesh
                .controller()
                .profile(&ts_id)
                .unwrap()
                .outbound_port,
            first_port
        );

        // 3) Rule targeting a DIFFERENT peer on the SAME mesh network is rejected.
        let mut m3 = Matchers::default();
        m3.domain_suffixes = vec!["lab.example.com".into()];
        let r3 = RouteRule::new("实验室", m3, RouteAction::mesh_via(office_b.clone()));
        let err = service.upsert_rule_in_group(r3, None).unwrap_err();
        assert!(
            err.to_string().contains("同时只能绑定一个分流出口"),
            "{err}"
        );

        // 4) Rule targeting a peer on a DIFFERENT mesh network succeeds simultaneously.
        let mut m4 = Matchers::default();
        m4.domain_suffixes = vec!["nas.example.net".into()];
        let r4 = RouteRule::new("工作室 NAS", m4, RouteAction::mesh_via(studio));
        service.upsert_rule_in_group(r4, None).unwrap();
        assert_eq!(
            service
                .inner
                .mesh
                .controller()
                .profile(&et_id)
                .unwrap()
                .exit_node,
            "10.144.0.11"
        );

        // 5) Compilation in both sing-box & Xray routes directly to the mesh gateway outbound
        // in Proxy mode and in Direct mode (without inserting resolve before Mesh rules).
        let settings = service.settings();
        let ctx = CompileContext::new(&settings, dir.path().join("data"), dir.path().join("run"));
        let model = service.model();
        let expected_tag = format!("node-{gw_id}");
        for mode in [WorkMode::Proxy, WorkMode::Direct] {
            let mut m = (*model).clone();
            m.work_mode = mode;

            let sb = SingBoxAdapter.compile(&m, &settings, &ctx).unwrap();
            let sb_rules = sb.json["route"]["rules"].as_array().unwrap();
            assert!(
                sb_rules.iter().any(|r| {
                    r["domain_suffix"] == serde_json::json!(["git.example.com"])
                        && r["outbound"] == expected_tag
                }),
                "sing-box should route Mesh rule to gateway in {mode:?}"
            );
            assert!(
                !sb_rules.iter().any(|r| {
                    r["domain_suffix"] == serde_json::json!(["git.example.com"])
                        && r["action"] == "resolve"
                }),
                "sing-box must not pre-resolve Mesh rule domain in {mode:?}"
            );

            let xr = XrayAdapter.compile(&m, &settings, &ctx).unwrap();
            let xr_rules = xr.json["routing"]["rules"].as_array().unwrap();
            assert!(
                xr_rules.iter().any(|r| {
                    r["domain"] == serde_json::json!(["domain:git.example.com"])
                        && r["outboundTag"] == expected_tag
                }),
                "Xray should route Mesh rule to gateway in {mode:?}"
            );
        }

        // 6) Missing/disabled mesh gateway produces a warning and skips rule without falling back to default proxy.
        let mut missing_model = (*service.model()).clone();
        missing_model.remove_node(&gw_id);
        let sb_missing = SingBoxAdapter
            .compile(&missing_model, &settings, &ctx)
            .unwrap();
        assert!(
            sb_missing
                .warnings
                .iter()
                .any(|w| w.contains("组网出口") && w.contains("不可用"))
        );
        assert!(
            !sb_missing.json["route"]["rules"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["domain_suffix"] == serde_json::json!(["git.example.com"]))
        );
        let xr_missing = XrayAdapter
            .compile(&missing_model, &settings, &ctx)
            .unwrap();
        assert!(
            xr_missing
                .warnings
                .iter()
                .any(|w| w.contains("组网出口") && w.contains("不可用"))
        );
        assert!(
            !xr_missing.json["routing"]["rules"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["domain"] == serde_json::json!(["domain:git.example.com"]))
        );

        // 7) Disabling existing rules allows switching that mesh network to another peer,
        // and re-enabling the old conflicting rule is rejected.
        service.set_rule_enabled(&r1_id, false);
        service.set_rule_enabled(&r2_id, false);
        let mut m5 = Matchers::default();
        m5.domain_suffixes = vec!["lab.example.com".into()];
        service
            .upsert_rule_in_group(
                RouteRule::new("实验室", m5, RouteAction::mesh_via(office_b)),
                None,
            )
            .unwrap();
        assert_eq!(
            service
                .inner
                .mesh
                .controller()
                .profile(&ts_id)
                .unwrap()
                .exit_node,
            "100.64.0.12"
        );

        service.set_rule_enabled(&r1_id, true);
        let r1_after = service
            .model()
            .routing
            .rules
            .iter()
            .find(|r| r.id == r1_id)
            .unwrap()
            .enabled;
        assert!(!r1_after, "conflicting mesh rule must remain disabled");
    }

    #[test]
    fn mesh_route_provisions_exit_binding_while_profile_is_connected() {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::with_paths(AppPaths::from_root(dir.path())).unwrap();
        let profile = MeshProfile {
            id: "33333333-3333-4333-8333-333333333333".into(),
            name: "办公组网".into(),
            provider: MeshProvider::EasyTier,
            hostname: "home-win".into(),
            network_name: "demo-office".into(),
            network_secret: MeshSecret("demo-secret".into()),
            peers: vec!["tcp://192.0.2.1:11010".into()],
            ..Default::default()
        };
        let id = service.save_mesh_profile(profile.clone()).unwrap();
        service.inner.mesh.controller().set_trust_test_session(
            crate::mesh::MeshRuntimeView {
                profile_id: id.clone(),
                provider: MeshProvider::EasyTier,
                phase: MeshPhase::Connected,
                interface: "xrose-mesh-et-test".into(),
                addresses: vec!["192.0.2.4".into()],
                peers: vec![crate::mesh::MeshPeer {
                    id: "9001".into(),
                    name: "office-exit".into(),
                    addresses: vec!["192.0.2.8".into()],
                    online: true,
                    offers_exit: true,
                    ..Default::default()
                }],
                ..Default::default()
            },
            1,
        );

        let mut action = RouteAction::mesh_via(mesh_target(
            &id,
            "9001",
            MeshProvider::EasyTier,
            "office-exit",
            "192.0.2.8",
        ));
        let mut model = (*service.model()).clone();
        let prepared = service
            .prepare_mesh_route_for_model(&mut model, None, &mut action)
            .unwrap()
            .expect("connected profile should provision exit binding");
        assert_eq!(prepared.next_profile.exit_node, "192.0.2.8");
        assert!(prepared.next_profile.outbound_port >= 1024);
        assert_eq!(
            service
                .inner
                .mesh
                .controller()
                .profile(&id)
                .unwrap()
                .exit_node,
            "192.0.2.8"
        );
        assert!(model.node(&format!("mesh-exit-{id}")).is_some());

        // Unrelated connection edits must still be blocked while connected.
        let mut mutated = service.inner.mesh.controller().profile(&id).unwrap();
        mutated.network_name = "changed-while-connected".into();
        let err = service
            .inner
            .mesh
            .controller()
            .save_exit_binding(mutated)
            .unwrap_err();
        assert!(err.to_string().contains("请先断开组网"));
    }
}
