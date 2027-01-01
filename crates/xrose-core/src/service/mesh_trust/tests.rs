//! Two isolated owners on ephemeral loopback sockets, without a running mesh or helper.
use super::*;
use crate::{
    mesh::{MeshPeer, MeshPhase, MeshProfile, MeshRuntimeView, MeshSecret},
    model::{AppModel, Matchers, RouteAction, RouteRule},
    paths::AppPaths,
};
use std::{net::Ipv4Addr, sync::Arc};
use tokio::{net::TcpListener, sync::Semaphore};

struct Fixture {
    app: AppService,
    ctx: Session,
    _root: tempfile::TempDir,
}
fn fixture(name: &str, remote: &str) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let app = AppService::with_paths(AppPaths::from_root(root.path())).unwrap();
    let profile = MeshProfile {
        network_name: "test-network".into(),
        network_secret: MeshSecret("not-a-real-key".into()),
        hostname: name.into(),
        peers: vec!["tcp://192.0.2.1:11010".into()],
        ..Default::default()
    };
    let id = app.inner.mesh.controller().save(profile).unwrap();
    let view = MeshRuntimeView {
        profile_id: id.clone(),
        phase: MeshPhase::Connected,
        addresses: vec![name.into()],
        peers: vec![MeshPeer {
            id: remote.into(),
            name: remote.into(),
            online: true,
            addresses: vec![remote.into()],
            ..Default::default()
        }],
        ..Default::default()
    };
    app.inner.mesh.controller().set_trust_test_session(view, 7);
    let ctx = app.trust_context(&id, None).unwrap();
    Fixture {
        app,
        ctx,
        _root: root,
    }
}

async fn sockets() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let (tx, rx) = tokio::join!(
        TcpStream::connect(listener.local_addr().unwrap()),
        listener.accept()
    );
    (tx.unwrap(), rx.unwrap().0)
}
async fn pending(s: &AppService) -> PendingView {
    loop {
        if let Some(p) = s.trust_view().pending.into_iter().next() {
            return p;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}
fn permit() -> OwnedSemaphorePermit {
    Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap()
}

async fn pair(a: &Fixture, b: &Fixture) {
    let (tx, rx) = sockets().await;
    let slot = a
        .app
        .inner
        .mesh
        .trust()
        .pairing_slot(&a.ctx, false)
        .unwrap();
    assert!(b.app.inner.mesh.trust().pairing_slot(&b.ctx, true).is_err());
    b.app.set_mesh_pairing_window(&b.ctx.profile, true);
    let approve = async {
        let (x, y) = tokio::join!(pending(&a.app), pending(&b.app));
        let (
            RequestKind::Pair {
                verification: first,
            },
            RequestKind::Pair {
                verification: second,
            },
        ) = (x.kind, y.kind)
        else {
            panic!()
        };
        assert_eq!(first, second);
        a.app
            .answer_mesh_trust(&x.id, true, Default::default(), false);
        b.app
            .answer_mesh_trust(&y.id, true, Default::default(), false);
    };
    let (out, _, _) = tokio::join!(
        a.app.pair_channel(&a.ctx, tx, Some("peer-b"), slot, None),
        b.app
            .accept_mesh_trust(b.ctx.profile.clone(), 7, rx, true, permit()),
        approve
    );
    out.unwrap();
    for f in [a, b] {
        let view = f.app.trust_view();
        assert!(view.windows.is_empty() && view.pending.is_empty());
        assert_eq!(view.devices.len(), 1);
        assert!(view.devices[0].confirmed && view.devices[0].grants.is_empty());
    }
}

#[test]
fn paired_pull_approval_persistence_nonactive_source_and_revocation() {
    let (a, b) = (fixture("peer-a", "peer-b"), fixture("peer-b", "peer-a"));
    let mut model = AppModel::default();
    let rule = RouteRule::new(
        "approved",
        Matchers {
            domains: vec!["example.test".into()],
            ..Default::default()
        },
        RouteAction::direct(),
    );
    let key = format!("rule:{}", rule.id);
    model.routing.rules.push(rule.clone());
    let mut other = rule.clone();
    other.id = "private".into();
    other.name = "private".into();
    model.routing.rules.push(other);
    let source = b.app.inner.store.save_active_profile(&model).unwrap();
    b.app.set_active_profile_for_test(Some(source.clone()));
    a.app.inner.rt.block_on(async {
        timeout(Duration::from_secs(15), async {
            pair(&a, &b).await;
            let state = &a.app.inner.mesh.trust();
            let c = state
                .contact(Some(&a.ctx.profile), |_, d| d.peer == "peer-b")
                .unwrap();
            assert!(state.contact(Some(&b.ctx.profile), |_, _| true).is_err());
            let (tx, rx) = sockets().await;
            let approve = async {
                let p = pending(&b.app).await;
                let RequestKind::Config { rows, .. } = p.kind else {
                    panic!()
                };
                assert!(rows.iter().any(|r| r.key == key && !r.sensitive));
                b.app
                    .answer_mesh_trust(&p.id, true, BTreeSet::from([key.clone()]), true);
                b.app
                    .answer_mesh_trust(&p.id, true, Default::default(), false);
            };
            let (result, server, _) = tokio::join!(
                a.app.pull(&a.ctx, &c, tx),
                b.app.serve_configuration(&b.ctx, rx, permit()),
                approve
            );
            server.unwrap();
            let got = result.unwrap();
            assert_eq!(got.items.len(), 1);
            assert_eq!(got.items[0].key(), key);
            let restored = State::load(&b.app.inner.store, &b.app.inner.paths);
            let d = restored.contact(Some(&b.ctx.profile), |_, _| true).unwrap();
            assert_eq!(d.device.grants.len(), 1);
            let new_id = b
                .app
                .inner
                .store
                .save_profile(&AppModel::default())
                .unwrap();
            b.app.inner.store.set_active_profile(&new_id).unwrap();
            b.app.set_active_profile_for_test(Some(new_id));
            let (tx, rx) = sockets().await;
            let choose = async {
                let p = pending(&a.app).await;
                let RequestKind::Choose { offers } = p.kind else {
                    panic!()
                };
                assert_eq!(offers.len(), 1);
                assert!(!offers[0].label.contains("private"));
                a.app
                    .answer_mesh_trust(&p.id, true, BTreeSet::from([offers[0].id.clone()]), false);
            };
            let (result, server, _) = tokio::join!(
                a.app.pull(&a.ctx, &c, tx),
                b.app.serve_configuration(&b.ctx, rx, permit()),
                choose
            );
            server.unwrap();
            assert!(got == result.unwrap());
            let (id, g) = d.device.grants.first_key_value().unwrap();
            model
                .routing
                .rules
                .iter_mut()
                .find(|r| r.id == rule.id)
                .unwrap()
                .name
                .push('!');
            b.app
                .inner
                .store
                .save_profile_with_id(&source, &model)
                .unwrap();
            assert!(b.app.publication_data(g).is_err());
            assert!(b.app.publications(&d).unwrap().is_empty());
            b.app.remove_trust(&d.id, false, Some(id)).unwrap();
            assert!(
                b.app
                    .check_contact(&b.ctx, &d)
                    .unwrap()
                    .device
                    .grants
                    .is_empty()
            );
            b.app.remove_trust(&d.id, true, None).unwrap();
            assert!(b.app.check_contact(&b.ctx, &d).is_err());
            a.app.invalidate_trust(&a.ctx.profile).unwrap();
            assert!(a.app.check_contact(&a.ctx, &c).is_err());
        })
        .await
        .expect("pair and review finished")
    });
}

#[test]
fn incomplete_pairing_never_authorizes_and_can_be_replaced() {
    let a = fixture("peer-a", "peer-b");
    let n = a.app.network_for_trust(&a.ctx, true).unwrap();
    let mut d = Device {
        key: [4; 32],
        peer: "peer-b".into(),
        locator: vec!["peer-b".into()],
        name: "fixture".into(),
        pairing_id: "partial".into(),
        confirmed: false,
        blocked: false,
        deny_config: false,
        file_grant: None,
        cancel: Default::default(),
        grants: BTreeMap::new(),
    };
    a.app.record_pair(&a.ctx, &n.epoch, d.clone()).unwrap();
    let state = &a.app.inner.mesh.trust();
    assert!(state.contact(None, |_, _| true).is_err());
    // An aborted unconfirmed draft never blocks re-pairing when the remote resets its key.
    d.key = [5; 32];
    a.app.record_pair(&a.ctx, &n.epoch, d.clone()).unwrap();
    let mut old = d.clone();
    old.confirmed = true;
    d.pairing_id = "confirmed".into();
    a.app.record_pair(&a.ctx, &n.epoch, d.clone()).unwrap();
    assert!(a.app.record_pair(&a.ctx, &n.epoch, old).is_err());
    d.confirmed = true;
    a.app.record_pair(&a.ctx, &n.epoch, d).unwrap();
    let contact = state.contact(None, |_, _| true).unwrap();
    let net = a.app.inner.mesh.controller().snapshot().networks.remove(0);
    a.app.inner.mesh.controller().set_trust_test_session(net, 8);
    assert!(a.app.check_contact(&a.ctx, &contact).is_err());
    let new = a.app.trust_context(&a.ctx.profile, Some(8)).unwrap();
    assert!(a.app.check_contact(&new, &contact).is_ok());
    let live = state.contact(None, |_, _| true).unwrap();
    assert!(!live.device.cancel.is_cancelled());
    assert!(live.device.grants.is_empty() && live.device.file_grant.is_none());
    let dir = a.app.paths().data_dir.clone();
    a.app.remember_files(&live, 2, 900, &dir).unwrap();
    assert!(a.app.files_remembered(&live, 2, 900, &dir));
    assert!(!a.app.files_remembered(&live, 3, 900, &dir));
    assert!(!a.app.files_remembered(&live, 1, 901, &dir));
    assert!(
        !a.app
            .files_remembered(&live, 1, 500, &dir.join("elsewhere"))
    );
    a.app.clear_file_grant(&live.id).unwrap();
    assert!(live.device.cancel.is_cancelled());
    let live = state.contact(None, |_, _| true).unwrap();
    assert!(!a.app.files_remembered(&live, 1, 1, &dir));
    a.app.configure_access(&live.id, true).unwrap();
    assert!(live.device.cancel.is_cancelled());
    assert!(state.devices().devices[0].deny_config);
    a.app.configure_access(&live.id, false).unwrap();
    assert!(!state.devices().devices[0].deny_config);
}

#[test]
fn one_use_requests_and_independent_quotas() {
    let state = State::default();
    let mut slots = Vec::new();
    for i in 0..MAX_PENDING {
        slots.push(
            state
                .request_slot(&format!("d{}", i / MAX_PER_DEVICE), &i.to_string())
                .unwrap(),
        );
        if i == 2 {
            assert!(state.request_slot("d0", "extra").is_err());
        }
    }
    assert!(state.request_slot("d9", "request").is_err());
    drop(slots);
    assert!(state.request_slot("d0", "0").is_err());
    assert!(state.request_slot("d9", "request").is_ok());
}

#[test]
fn remote_pair_rejection_retires_prompt_and_key_change_fails_fast() {
    let (a, b, c) = (
        fixture("peer-a", "peer-b"),
        fixture("peer-b", "peer-a"),
        fixture("peer-b", "peer-a"),
    );
    a.app.inner.rt.block_on(async {
        timeout(Duration::from_secs(15), async {
            // 1. Remote rejection during SAS verification retires the local prompt.
            let (tx, rx) = sockets().await;
            let slot = a
                .app
                .inner
                .mesh
                .trust()
                .pairing_slot(&a.ctx, false)
                .unwrap();
            b.app.set_mesh_pairing_window(&b.ctx.profile, true);
            let reject_b = async {
                let (_, y) = tokio::join!(pending(&a.app), pending(&b.app));
                b.app
                    .answer_mesh_trust(&y.id, false, Default::default(), false);
            };
            let (out_a, _, _) = tokio::join!(
                a.app.pair_channel(&a.ctx, tx, Some("peer-b"), slot, None),
                b.app
                    .accept_mesh_trust(b.ctx.profile.clone(), 7, rx, true, permit()),
                reject_b
            );
            assert!(out_a.is_err());
            assert!(a.app.trust_view().pending.is_empty());
            assert!(b.app.trust_view().pending.is_empty());

            // 2. Pair normally, then attempt pairing with a different peer key on the same peer id.
            pair(&a, &b).await;
            let (tx, rx) = sockets().await;
            let slot = a
                .app
                .inner
                .mesh
                .trust()
                .pairing_slot(&a.ctx, false)
                .unwrap();
            c.app.set_mesh_pairing_window(&c.ctx.profile, true);
            let (out_a, _) = tokio::join!(
                a.app.pair_channel(&a.ctx, tx, Some("peer-b"), slot, None),
                c.app
                    .accept_mesh_trust(c.ctx.profile.clone(), 7, rx, true, permit()),
            );
            assert!(out_a.is_err());
            assert!(a.app.trust_view().pending.is_empty());
        })
        .await
        .expect("rejection and key-change test finished")
    });
}

#[test]
fn easytier_reconnect_ephemeral_peer_id_preserves_pull_and_enforces_block() {
    let setup_et = |local_ip: &str, remote_id: &str, remote_ip: &str| -> Fixture {
        let root = tempfile::tempdir().unwrap();
        let app = AppService::with_paths(AppPaths::from_root(root.path())).unwrap();
        let profile = MeshProfile {
            network_name: "test-network".into(),
            network_secret: MeshSecret("not-a-real-key".into()),
            hostname: "et-node".into(),
            peers: vec!["tcp://192.0.2.1:11010".into()],
            ..Default::default()
        };
        let id = app.inner.mesh.controller().save(profile).unwrap();
        let view = MeshRuntimeView {
            profile_id: id.clone(),
            phase: MeshPhase::Connected,
            addresses: vec![local_ip.into()],
            peers: vec![MeshPeer {
                id: remote_id.into(),
                name: "remote-et".into(),
                online: true,
                addresses: vec![remote_ip.into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        app.inner.mesh.controller().set_trust_test_session(view, 11);
        let ctx = app.trust_context(&id, None).unwrap();
        Fixture {
            app,
            ctx,
            _root: root,
        }
    };

    let a = setup_et("10.126.126.1", "1001", "10.126.126.2");
    let b = setup_et("10.126.126.2", "2001", "10.126.126.1");
    let mut model = AppModel::default();
    let rule = RouteRule::new(
        "et-rule",
        Matchers {
            domains: vec!["easytier.example.test".into()],
            ..Default::default()
        },
        RouteAction::direct(),
    );
    let rule_key = format!("rule:{}", rule.id);
    model.routing.rules.push(rule);
    let source = b.app.inner.store.save_active_profile(&model).unwrap();
    b.app.set_active_profile_for_test(Some(source));

    a.app.inner.rt.block_on(async {
        timeout(Duration::from_secs(15), async {
            let (tx, rx) = sockets().await;
            let slot = a
                .app
                .inner
                .mesh
                .trust()
                .pairing_slot(&a.ctx, false)
                .unwrap();
            b.app.set_mesh_pairing_window(&b.ctx.profile, true);
            let approve = async {
                let (x, y) = tokio::join!(pending(&a.app), pending(&b.app));
                a.app
                    .answer_mesh_trust(&x.id, true, Default::default(), false);
                b.app
                    .answer_mesh_trust(&y.id, true, Default::default(), false);
            };
            let (paired, _, _) = tokio::join!(
                a.app.pair_channel(&a.ctx, tx, Some("1001"), slot, None),
                b.app
                    .accept_mesh_trust(b.ctx.profile.clone(), 11, rx, true, permit()),
                approve
            );
            paired.unwrap();

            // Simulate EasyTier reconnect where remote peer gets a fresh u32 peer_id ("9009").
            let mut net = a.app.inner.mesh.controller().snapshot().networks.remove(0);
            net.peers[0].id = "9009".into();
            a.app
                .inner
                .mesh
                .controller()
                .set_trust_test_session(net, 12);
            let reconnected_ctx = a.app.trust_context(&a.ctx.profile, Some(12)).unwrap();
            assert_eq!(a.app.trust_view().devices[0].peer, "9009");
            let contact = a.app.contact_for_peer(&reconnected_ctx, "9009").unwrap();

            let (tx, rx) = sockets().await;
            let allow_pull = async {
                let p = pending(&b.app).await;
                b.app
                    .answer_mesh_trust(&p.id, true, BTreeSet::from([rule_key.clone()]), false);
            };
            let (pulled, served, _) = tokio::join!(
                a.app.pull(&reconnected_ctx, &contact, tx),
                b.app.serve_configuration(&b.ctx, rx, permit()),
                allow_pull
            );
            served.unwrap();
            assert_eq!(pulled.unwrap().items[0].key(), rule_key);

            // Blocking the device must also block SSH target resolution after another peer_id rotation.
            a.app.remove_trust(&contact.id, true, None).unwrap();
            let mut net = a.app.inner.mesh.controller().snapshot().networks.remove(0);
            net.peers[0].id = "9999".into();
            a.app
                .inner
                .mesh
                .controller()
                .set_trust_test_session(net, 13);
            assert_eq!(a.app.trust_view().devices[0].peer, "9999");
            let err = a
                .app
                .mesh_ssh_target(&a.ctx.profile, "9999")
                .err()
                .expect("blocked EasyTier peer must be rejected")
                .to_string();
            assert!(err.contains("已被阻止"));
        })
        .await
        .expect("easytier reconnect test finished")
    });
}

#[test]
fn consecutive_rejections_throttle_remote_requests_and_approval_resets_streak() {
    let mut queue = Queue::default();
    let base = Instant::now();
    let make_pending = |id: &str, kind: RequestKind, now: Instant| -> Pending {
        let (tx, _rx) = oneshot::channel();
        Pending {
            view: PendingView {
                id: id.into(),
                profile: "net".into(),
                name: "peer".into(),
                remaining: 60,
                kind,
            },
            device: "dev-1".into(),
            generation: Some(1),
            expiry: now + WAIT,
            reply: tx,
        }
    };
    let cfg_kind = || RequestKind::Config {
        rows: Vec::new(),
        publish_only: false,
        source_label: "Default".into(),
    };
    let file_kind = || RequestKind::Files {
        entries: vec![("a.txt".into(), 4)],
        manual: false,
    };

    // First rejection does not throttle an immediate retry.
    queue
        .reserve(make_pending("r1", cfg_kind(), base), base)
        .unwrap();
    queue.pending.remove("r1");
    queue.record_decision("dev-1", &cfg_kind(), false, base);
    queue
        .reserve(make_pending("r2", cfg_kind(), base), base)
        .unwrap();
    queue.pending.remove("r2");

    // Second consecutive rejection activates rate limiting.
    queue.record_decision("dev-1", &cfg_kind(), false, base);
    assert!(
        queue
            .reserve(make_pending("r3", cfg_kind(), base), base)
            .is_err()
    );

    // After cooldown expires, approving resets the streak.
    let after = base + Duration::from_secs(11);
    queue
        .reserve(make_pending("r4", cfg_kind(), after), after)
        .unwrap();
    queue.pending.remove("r4");
    queue.record_decision("dev-1", &cfg_kind(), true, after);
    queue.record_decision("dev-1", &cfg_kind(), false, after);
    queue
        .reserve(make_pending("r5", cfg_kind(), after), after)
        .unwrap();
    queue.pending.remove("r5");

    // Controlled file requests share the consecutive rejection limiter.
    queue.record_decision("dev-1", &file_kind(), false, after);
    assert!(
        queue
            .reserve(make_pending("f1", file_kind(), after), after)
            .is_err()
    );
}

#[test]
fn intact_on_disk_vault_is_reloaded_without_locking_when_revision_races() {
    let a = fixture("peer-a", "peer-b");
    let net = a.app.network_for_trust(&a.ctx, true).unwrap();
    assert!(a.app.trust_view().error.is_none());

    // Simulate an external writer advancing the revision with valid JSON while disk stays healthy.
    let (disk_rev, raw) = a
        .app
        .inner
        .store
        .load_mesh_trust(&a.app.inner.paths)
        .unwrap()
        .unwrap();
    a.app
        .inner
        .store
        .save_mesh_trust(&a.app.inner.paths, disk_rev, &raw)
        .unwrap();

    let d = Device {
        key: [8; 32],
        peer: "peer-b".into(),
        locator: vec!["peer-b".into()],
        name: "fixture".into(),
        pairing_id: "race".into(),
        confirmed: false,
        blocked: false,
        deny_config: false,
        file_grant: None,
        cancel: Default::default(),
        grants: BTreeMap::new(),
    };
    assert!(a.app.record_pair(&a.ctx, &net.epoch, d.clone()).is_err());
    assert!(a.app.trust_view().error.is_none());
    // Retry immediately succeeds against the reloaded revision.
    a.app.record_pair(&a.ctx, &net.epoch, d).unwrap();

    // Real corruption still fails closed and locks the vault.
    std::fs::remove_file(a.app.inner.paths.data_dir.join("mesh-trust.bin")).unwrap();
    assert!(a.app.invalidate_trust(&a.ctx.profile).is_err());
    assert!(a.app.trust_view().error.is_some());
}
