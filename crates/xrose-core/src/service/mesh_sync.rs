//! Configurations are shared by explicit, expiring offers and committed after review.
use super::{
    AppService, ConfigSubdomain, OpKind, ToastLevel, config_store::JointUpdate,
    mesh_discovery::Target,
};
use crate::{
    Error, Result,
    mesh::{
        MeshPhase,
        sync::{
            self, Hello, Offer, ShareMode,
            data::{Bundle, Category, Difference, ReviewRow},
        },
    },
};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SyncView {
    pub sharing_profile: Option<String>,
    #[serde(default)]
    pub sharing_mode: ShareMode,
    #[serde(default)]
    pub catalog: Option<Arc<ShareCatalog>>,
    pub review: Option<Arc<Review>>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Review {
    pub id: String,
    pub profile: String,
    pub peer: String,
    pub rows: Vec<ReviewRow>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShareCatalog {
    pub id: String,
    pub profile: String,
    pub rows: Vec<crate::mesh::sync::data::ShareRow>,
}
struct Draft {
    generation: u64,
    created: Instant,
    view: Arc<ShareCatalog>,
    active: Option<String>,
    bundle: Bundle,
}
struct Pending {
    view: Arc<Review>,
    active: String,
    baseline: Bundle,
    incoming: Bundle,
}
#[derive(Default)]
pub(super) struct SyncState {
    pub(super) discovered: RwLock<BTreeMap<Target, Hello>>,
    pub(super) offer: Mutex<Option<Arc<Offer>>>,
    pending: Mutex<Option<Arc<Pending>>>,
    draft: Mutex<Option<Arc<Draft>>>,
}
impl SyncState {
    pub(super) fn expire_shares(
        &self,
        sessions: &BTreeMap<String, crate::mesh::controller::DiscoverySession>,
    ) {
        let connected = |id: &str, generation: u64| {
            sessions.get(id).is_some_and(|s| s.generation == generation)
        };
        self.offer
            .lock()
            .take_if(|o| o.expires <= Instant::now() || !connected(&o.profile, o.generation));
        self.draft.lock().take_if(|d| {
            d.created.elapsed() >= Duration::from_secs(600)
                || !connected(&d.view.profile, d.generation)
        });
    }
}
impl AppService {
    pub(super) fn sync_view(&self) -> SyncView {
        let (sharing_profile, sharing_mode) = self
            .inner
            .mesh
            .sync()
            .offer
            .lock()
            .as_ref()
            .filter(|o| o.expires > Instant::now())
            .map(|o| (Some(o.profile.clone()), o.mode))
            .unwrap_or_default();
        SyncView {
            catalog: self
                .inner
                .mesh
                .sync()
                .draft
                .lock()
                .as_ref()
                .map(|d| d.view.clone()),
            sharing_profile,
            sharing_mode,
            review: self
                .inner
                .mesh
                .sync()
                .pending
                .lock()
                .as_ref()
                .map(|p| p.view.clone()),
        }
    }
    fn sync_capture(&self, cats: &BTreeSet<Category>) -> Bundle {
        let cfg = self.config_state();
        let mesh = self.inner.mesh.controller().profiles();
        Bundle::capture(&cfg.model, &cfg.subscriptions, &mesh, cats)
    }
    fn sync_baseline(&self) -> Bundle {
        let cfg = self.config_state();
        let mesh = self.inner.mesh.controller().profiles();
        Bundle::local(&cfg.model, &cfg.subscriptions, &mesh)
    }
    pub fn prepare_mesh_share(&self, profile: String) {
        let Some(generation) = self
            .inner
            .mesh
            .controller()
            .discovery_sessions()
            .get(&profile)
            .map(|s| s.generation)
        else {
            self.toast(ToastLevel::Warning, "请先连接要共享的组网");
            return;
        };
        let service = self.clone();
        let Some(_op) = self.inner.shell.ops().try_acquire_one(OpKind::MeshShare) else {
            return;
        };
        self.inner.rt.spawn_blocking(move || {
            let _op = _op;
            let active = service.active_profile_id();
            let bundle = service.sync_capture(&Category::ALL.into());
            let view = Arc::new(ShareCatalog {
                id: crate::util::new_id("share"),
                profile,
                rows: bundle.catalog(),
            });
            *service.inner.mesh.sync().draft.lock() = Some(Arc::new(Draft {
                generation,
                created: Instant::now(),
                view,
                active,
                bundle,
            }));
            service.publish_mesh_view();
        });
    }
    pub fn close_mesh_share(&self, profile: &str) {
        self.inner
            .mesh
            .sync()
            .draft
            .lock()
            .take_if(|d| d.view.profile == profile);
        self.publish_mesh_view();
    }
    pub fn offer_mesh_data(&self, profile: String, draft_id: String, keys: BTreeSet<String>) {
        self.offer_mesh_data_with_mode(profile, draft_id, keys, ShareMode::SharingCode);
    }
    pub fn offer_mesh_data_with_mode(
        &self,
        profile: String,
        draft_id: String,
        keys: BTreeSet<String>,
        mode: ShareMode,
    ) {
        if mode != ShareMode::SharingCode {
            self.toast(
                ToastLevel::Warning,
                "请使用临时共享码或向已配对设备定向发布",
            );
            return;
        }
        let service = self.clone();
        let Some(op) = self.inner.shell.ops().try_acquire_one(OpKind::MeshShare) else {
            return;
        };
        self.inner.rt.spawn_blocking(move || {
            let result = (|| -> Result<()> {
                if !service
                    .inner
                    .mesh
                    .controller()
                    .snapshot()
                    .networks
                    .iter()
                    .any(|n| n.profile_id == profile && n.phase == MeshPhase::Connected)
                {
                    return Err(Error::config("请先连接要共享的组网"));
                }
                let draft = service
                    .inner
                    .mesh
                    .sync()
                    .draft
                    .lock()
                    .as_ref()
                    .filter(|d| d.view.id == draft_id && d.view.profile == profile)
                    .cloned()
                    .ok_or_else(|| Error::config("请重新打开共享配置"))?;
                let bundle = super::mesh_trust::approved_selection(&draft.bundle, &keys)?;
                bundle.validate_legacy()?;
                let categories = draft
                    .view
                    .rows
                    .iter()
                    .filter(|r| keys.contains(&r.key))
                    .map(|r| r.category)
                    .collect();
                if draft.active != service.active_profile_id()
                    || service.sync_capture(&categories).selected(&keys)? != bundle
                {
                    return Err(Error::config(
                        "所选配置已更改，请重新打开共享配置并核对项目",
                    ));
                }
                let mut offer = Offer::new(profile.clone(), &bundle, mode)?;
                if draft.created.elapsed() >= Duration::from_secs(600)
                    || !service
                        .inner
                        .mesh
                        .controller()
                        .discovery_sessions()
                        .get(&profile)
                        .is_some_and(|s| s.generation == draft.generation)
                {
                    return Err(Error::other("当前共享会话已失效，请重新选择"));
                }
                offer.generation = draft.generation;
                service.close_mesh_share(&profile);
                *service.inner.mesh.sync().offer.lock() = Some(Arc::new(offer));
                service.publish_mesh_view();
                Ok(())
            })();
            drop(op);
            if let Err(e) = result {
                service.toast(ToastLevel::Error, e.to_string())
            }
        });
    }
    pub fn mesh_share_code(&self, profile: &str) -> Option<String> {
        self.inner
            .mesh
            .sync()
            .offer
            .lock()
            .as_ref()
            .filter(|o| o.profile == profile && o.expires > Instant::now())
            .and_then(|o| o.code())
    }
    pub fn stop_mesh_share(&self, profile: &str) {
        self.inner
            .mesh
            .sync()
            .offer
            .lock()
            .take_if(|o| o.profile == profile);
        self.publish_mesh_view();
    }
    pub fn receive_mesh_data(&self, profile: String, peer: String, code: String) {
        if code.trim().is_empty() {
            self.toast(ToastLevel::Warning, "请输入共享码");
            return;
        }
        self.receive_legacy(profile, peer, code);
    }
    pub fn receive_open_mesh_data(&self, profile: String, peer: String) {
        self.receive_legacy(profile, peer, String::new());
    }
    fn receive_legacy(&self, profile: String, peer: String, code: String) {
        let Some(op) = self.inner.shell.ops().try_acquire_one(OpKind::MeshSync) else {
            return;
        };
        let service = self.clone();
        self.spawn(async move {
            let result = async {
                let target = service.sync_target(&profile, &peer)?;
                if code.is_empty()
                    && !service
                        .inner
                        .mesh
                        .sync()
                        .discovered
                        .read()
                        .get(&target)
                        .is_some_and(|h| h.open_share)
                {
                    return Err(Error::other("对端没有公开共享，请使用共享码"));
                }
                let active = service
                    .active_profile_id()
                    .ok_or_else(|| Error::config("请先选择本地配置"))?;
                let incoming = tokio::time::timeout(Duration::from_secs(20), async {
                    sync::fetch(target.connect().await?, &code).await
                })
                .await
                .map_err(|_| Error::other("接收超时，请确认对端在线"))?
                .inspect_err(|_| {
                    // Show the code field immediately if a cached open offer has ended.
                    if code.trim().is_empty()
                        && let Some(hello) = service
                            .inner
                            .mesh
                            .sync()
                            .discovered
                            .write()
                            .get_mut(&target)
                    {
                        hello.open_share = false;
                    }
                })?;
                if target != service.sync_target(&profile, &peer)?
                    || service.active_profile_id().as_deref() != Some(active.as_str())
                {
                    return Err(Error::config("对端或本地配置已变化，请重新接收"));
                }
                service.install_mesh_review(profile, peer, active, incoming)
            }
            .await;
            drop(op);
            if let Err(e) = result {
                service.toast(ToastLevel::Error, e.to_string())
            }
        });
    }
    pub(super) fn install_mesh_review(
        &self,
        profile: String,
        peer: String,
        active: String,
        mut incoming: Bundle,
    ) -> Result<()> {
        if self.active_profile_id().as_deref() != Some(active.as_str()) {
            return Err(Error::config("当前配置已切换，请重新接收"));
        }
        incoming.validate()?;
        let baseline = self.sync_baseline();
        incoming.resolve_local_ids(&baseline);
        let view = Review {
            id: crate::util::new_id("sync"),
            profile,
            peer,
            rows: incoming.review(&baseline),
        };
        let mut pending = self.inner.mesh.sync().pending.lock();
        if pending.is_some() {
            return Err(Error::other("请先处理待合并的配置"));
        }
        *pending = Some(Arc::new(Pending {
            view: Arc::new(view),
            active,
            baseline,
            incoming,
        }));
        drop(pending);
        self.publish_mesh_view();
        Ok(())
    }
    pub fn cancel_mesh_review(&self, id: &str) {
        self.inner
            .mesh
            .sync()
            .pending
            .lock()
            .take_if(|p| p.view.id == id);
        self.publish_mesh_view();
    }
    pub fn merge_mesh_data(&self, id: String, keys: BTreeSet<String>) {
        let Some(op) = self.inner.shell.ops().try_acquire_one(OpKind::MeshSync) else {
            return;
        };
        let service = self.clone();
        self.spawn(async move {
            let _guard = service.inner.mesh.controller().operation.lock().await;
            let result = service.commit_mesh_review(&id, &keys);
            service.publish_mesh_view();
            drop(op);
            match result {
                Ok(()) => service.toast(ToastLevel::Success, "已合并所选配置"),
                Err(e) => service.toast(ToastLevel::Error, e.to_string()),
            };
        });
    }
    fn commit_mesh_review(&self, id: &str, keys: &BTreeSet<String>) -> Result<()> {
        let plan = self
            .inner
            .mesh
            .sync()
            .pending
            .lock()
            .as_ref()
            .filter(|p| p.view.id == id)
            .cloned()
            .ok_or_else(|| Error::config("预览已失效，请重新接收配置"))?;
        if self.active_profile_id().as_ref() != Some(&plan.active) {
            return Err(Error::config("当前配置已切换，请重新接收"));
        }
        let active_mesh = self
            .inner
            .mesh
            .controller()
            .snapshot()
            .networks
            .into_iter()
            .filter(|n| !matches!(n.phase, MeshPhase::Disconnected | MeshPhase::Failed))
            .map(|n| n.profile_id)
            .collect();
        let (changed, mesh_changed) = self.commit_joint_config(|cfg| {
            if cfg.profile_id.as_ref() != Some(&plan.active)
                || !self
                    .inner
                    .mesh
                    .sync()
                    .pending
                    .lock()
                    .as_ref()
                    .is_some_and(|p| Arc::ptr_eq(p, &plan))
            {
                return Err(Error::config("预览已失效，请重新接收配置"));
            }
            let (next_model, next_subs, mesh_changed) =
                self.inner.mesh.controller().with_profiles_write(|mesh| {
                    let current = Bundle::local(&cfg.model, &cfg.subscriptions, mesh);
                    if current != plan.baseline {
                        return Err(Error::config("本机配置已更改，请重新接收并核对差异"));
                    }
                    if plan
                        .view
                        .rows
                        .iter()
                        .any(|r| keys.contains(&r.key) && r.difference == Difference::Identical)
                    {
                        return Err(Error::config("相同项目无需合并"));
                    }
                    let (mut m, mut s, mut n) = (
                        (*cfg.model).clone(),
                        (*cfg.subscriptions).clone(),
                        mesh.clone(),
                    );
                    plan.incoming
                        .merge(keys, &mut m, &mut s, &mut n, &active_mesh)?;
                    let changed = m != *cfg.model;
                    if changed {
                        m.updated_at = crate::util::now_unix();
                    }
                    let subs_changed = s != *cfg.subscriptions;
                    let mesh_changed = n != *mesh;
                    self.inner.store.commit_mesh_sync(
                        &plan.active,
                        changed.then_some(&m),
                        (&cfg.subscriptions, &s),
                        (mesh, &n),
                    )?;
                    *mesh = n;
                    Ok((
                        changed.then_some(m),
                        subs_changed.then_some(s),
                        mesh_changed,
                    ))
                })?;
            let changed = next_model.is_some();
            let subs_changed = next_subs.is_some();
            let update = JointUpdate {
                model: next_model.map(|m| (m, ConfigSubdomain::ALL.to_vec())),
                subscriptions: next_subs,
                bump_subscriptions: subs_changed,
                bump_mesh: mesh_changed,
                refresh_profiles: changed,
            };
            Ok((update, (changed, mesh_changed)))
        })?;
        if mesh_changed {
            self.refresh_trust();
        }
        self.inner
            .mesh
            .sync()
            .pending
            .lock()
            .take_if(|p| p.view.id == id);
        if changed {
            self.mark_dirty();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        mesh::{MeshProfile, MeshProvider},
        model::{AppModel, Matchers, Node, Protocol, RouteAction, RouteRule},
        paths::AppPaths,
        subscription::Subscription,
    };
    fn preview(service: &AppService, bundle: Bundle) -> Review {
        let local = service.sync_baseline();
        let view = Review {
            id: crate::util::new_id("sync"),
            profile: "network".into(),
            peer: "peer".into(),
            rows: bundle.review(&local),
        };
        *service.inner.mesh.sync().pending.lock() = Some(Arc::new(Pending {
            view: Arc::new(view.clone()),
            active: service.active_profile_id().unwrap(),
            baseline: local,
            incoming: bundle,
        }));
        view
    }
    #[test]
    fn selective_merge_is_atomic_durable_and_repeatable() {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::with_paths(AppPaths::from_root(dir.path())).unwrap();
        let mut source = AppModel::default();
        let node = Node::new("test", Protocol::Socks, "proxy.example.test", 1080);
        source.add_nodes([node.clone()]);
        let mut matches = Matchers::default();
        matches.domains = vec!["example.test".into()];
        source
            .routing
            .rules
            .push(RouteRule::new("test", matches, RouteAction::direct()));
        let sub = Subscription::new("fixture", "https://example.test/list");
        let mesh = MeshProfile {
            provider: MeshProvider::Tailscale,
            hostname: "sender".into(),
            advertise_exit_node: true,
            ..Default::default()
        };
        let bundle = Bundle::capture(
            &source,
            &[sub],
            std::slice::from_ref(&mesh),
            &Category::ALL.into(),
        );
        let review = preview(&service, bundle.clone());
        assert_eq!(review.rows.len(), 4);
        let keys = review
            .rows
            .iter()
            .filter(|r| r.category != Category::Subscriptions)
            .map(|r| r.key.clone())
            .collect();
        service.inner.store.with_sync_test_failure();
        assert!(service.commit_mesh_review(&review.id, &keys).is_err());
        assert!(service.model().node(&node.id).is_none());
        let active = service.active_profile_id().unwrap();
        assert!(
            service
                .inner
                .store
                .load_profile(&active)
                .unwrap()
                .unwrap()
                .model
                .node(&node.id)
                .is_none()
        );
        service.inner.store.remove_sync_test_failure();
        service.commit_mesh_review(&review.id, &keys).unwrap();
        assert!(
            service
                .inner
                .store
                .load_profile(&active)
                .unwrap()
                .unwrap()
                .model
                .node(&node.id)
                .is_some()
        );
        assert!(service.inner.store.subscriptions().unwrap().is_empty());
        let received = service.inner.store.mesh_profiles().unwrap().pop().unwrap();
        assert_eq!(received.id, mesh.id);
        assert_ne!(received.hostname, mesh.hostname);
        assert!(!received.advertise_exit_node);
        let again = preview(&service, bundle.clone());
        assert!(
            again
                .rows
                .iter()
                .filter(|r| r.category != Category::Subscriptions)
                .all(|r| r.difference == Difference::Identical)
        );
        let mut changed = source;
        changed.node_mut(&node.id).unwrap().name = "changed".into();
        let diff = preview(
            &service,
            Bundle::capture(&changed, &[], &[], &[Category::Nodes].into()),
        );
        assert_eq!(diff.rows[0].difference, Difference::Conflict);
        service.with_model_for_test(|model| {
            model.node_mut(&node.id).unwrap().name = "concurrent".into();
        });
        assert!(
            service
                .commit_mesh_review(&diff.id, &[diff.rows[0].key.clone()].into())
                .is_err()
        );
        assert_eq!(service.model().node(&node.id).unwrap().name, "concurrent");
    }
}
