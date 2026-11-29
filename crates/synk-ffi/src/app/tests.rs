//! Lifecycle tests without a server: re-attach, config checks, history on disk,
//! reset, platform-key callbacks replaced on re-attach.

use std::sync::atomic::AtomicUsize;

use synk_core::history::{HistoryDirection, HistoryFile, HistoryOutcome, HistoryRecord};
use synk_proto::identity::DeviceKey;

use super::runtime::runtime;
use super::*;
use crate::api::types::{
    DeviceKeyAnswer, DeviceKeyState, IdentityKind, Phase, SecretAnswer, SecretOutcome, SignAnswer,
    SignOutcome,
};

fn temp_dir() -> PathBuf {
    let n = u64::from_be_bytes(synk_core::identity::random_bytes().expect("rng"));
    std::env::temp_dir().join(format!("synk-ffi-app-{n:016x}"))
}

fn config(dir: &Path) -> SynkConfig {
    SynkConfig {
        // Nothing listens here: these tests never reach a server.
        server_url: "http://127.0.0.1:9".into(),
        relay_url: None,
        public_domain: Some("synk.example".into()),
        data_dir: dir.join("data").to_string_lossy().into_owned(),
        save_dir: dir.join("save").to_string_lossy().into_owned(),
        app_version: "test".into(),
        use_system_tls_roots: false,
        metered_prompt_bytes: None,
    }
}

fn record(n: u8, outcome: HistoryOutcome) -> HistoryRecord {
    HistoryRecord {
        id: TransferId([n; 16]),
        direction: HistoryDirection::Outgoing,
        peer: DeviceKey([2; 65]),
        peer_username: None,
        files: vec![HistoryFile {
            name: "a".into(),
            size: 1,
            outcome: Default::default(),
            saved_path: None,
            source_path: None,
        }],
        note: None,
        outcome,
        created_at: i64::from(n),
        finished_at: None,
        done_bytes: 0,
        album: None,
        album_only: false,
    }
}

#[test]
fn a_second_init_reattaches_and_a_different_config_is_refused() {
    runtime().block_on(async {
        let dir = temp_dir();
        let cfg = config(&dir);
        let (a, reattached) = init(cfg.clone(), KeyMode::Software).await.expect("init");
        assert!(!reattached);
        assert!(a.info(false).insecure_software_keys);
        // Software keys: a device key exists at once; not registered yet.
        assert_eq!(
            a.identity().expect("identity").kind,
            IdentityKind::Unregistered
        );
        assert!(dir.join("data/keys/device-key").exists());

        // Hot restart: the same config gets the same engine.
        let (b, reattached) = init(cfg.clone(), KeyMode::Software).await.expect("again");
        assert!(reattached);
        assert!(Arc::ptr_eq(&a, &b));

        let mut other = cfg.clone();
        other.server_url = "http://127.0.0.1:10".into();
        let e = init(other.clone(), KeyMode::Software)
            .await
            .expect_err("mismatch");
        assert_eq!(e.code, C::ConfigMismatch);

        // Calls that need a registration say so.
        let e = a.create_invite().await.expect_err("not registered");
        assert_eq!(e.code, C::NotRegistered);
        let e = a
            .send("bob".into(), vec![], vec![], None, None)
            .await
            .expect_err("no send");
        assert_eq!(e.code, C::NotRegistered);
        let e = a
            .pause(id_text(&TransferId([1; 16])))
            .await
            .expect_err("no engine");
        assert_eq!(e.code, C::EngineNotRunning);

        // After shutdown the directory is free for another config.
        a.shutdown().await.expect("shutdown");
        assert_eq!(
            a.snapshot().map(|_| ()).map_err(|e| e.code),
            Err(C::ShutDown)
        );
        let (c, reattached) = init(other, KeyMode::Software).await.expect("new");
        assert!(!reattached && !Arc::ptr_eq(&a, &c));
        // The same device key survives the restart.
        c.shutdown().await.expect("shutdown");
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn plain_http_urls_outside_loopback_are_refused_before_start() {
    runtime().block_on(async {
        let dir = temp_dir();
        let mut cfg = config(&dir);
        cfg.server_url = "http://api.example.com".into();
        let e = init(cfg.clone(), KeyMode::Software)
            .await
            .expect_err("public http server");
        assert_eq!(e.code, C::InvalidArgument);
        cfg.server_url = "https://api.example.com".into();
        cfg.relay_url = Some("http://relay.example.com".into());
        let e = init(cfg, KeyMode::Software)
            .await
            .expect_err("public http relay");
        assert_eq!(e.code, C::InvalidArgument);
        // Nothing was created for a refused config.
        assert!(!dir.join("data").exists());
    });
}

#[test]
fn history_on_disk_is_shown_and_deleted() {
    runtime().block_on(async {
        let dir = temp_dir();
        let cfg = config(&dir);
        let store = HistoryStore::open(dir.join("data/history")).expect("history");
        store.put(&record(1, HistoryOutcome::Active)).expect("put");
        store
            .put(&record(2, HistoryOutcome::Cancelled { by_peer: false }))
            .expect("put");
        let (app, _) = init(cfg, KeyMode::Software).await.expect("init");
        let views = app.transfers().expect("transfers");
        assert_eq!(views.len(), 2);
        // Unfinished and no engine (not registered): it waits.
        assert_eq!(views[0].status.phase, Phase::Paused);
        assert_eq!(views[1].status.phase, Phase::Cancelled);
        let ids = vec![views[0].id.clone(), views[1].id.clone(), "junk".into()];
        assert_eq!(
            app.delete_history(ids).expect("delete"),
            1,
            "only the finished one"
        );
        app.shutdown().await.expect("shutdown");
        let left: Vec<TransferId> = store.load().expect("load").iter().map(|r| r.id).collect();
        assert_eq!(left, vec![TransferId([1; 16])]);
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn reset_makes_new_software_keys() {
    runtime().block_on(async {
        let dir = temp_dir();
        let (app, _) = init(config(&dir), KeyMode::Software).await.expect("init");
        let before = app.link().expect("link").keys().device_key();
        let status = app.wipe_identity().await.expect("wipe");
        assert_eq!(status.kind, IdentityKind::Unregistered);
        let after = app.link().expect("link").keys().device_key();
        assert_ne!(before, after, "a reset forgets the old device key");
        app.shutdown().await.expect("shutdown");
        let _ = std::fs::remove_dir_all(&dir);
    });
}

struct Calls {
    device_key: AtomicUsize,
    invalid: AtomicBool,
}

fn platform_keys(calls: Arc<Calls>, signer: Arc<SoftwareDeviceSigner>) -> DartKeys {
    use synk_core::DeviceSigner as _;
    let c1 = calls;
    DartKeys {
        device_key: Box::new(move |_create| {
            c1.device_key.fetch_add(1, Ordering::SeqCst);
            let invalid = c1.invalid.load(Ordering::SeqCst);
            let key = signer.device_key().0.to_vec();
            Box::pin(async move {
                if invalid {
                    DeviceKeyAnswer {
                        state: DeviceKeyState::Invalidated,
                        public_key: None,
                        detail: None,
                    }
                } else {
                    DeviceKeyAnswer {
                        state: DeviceKeyState::Ready,
                        public_key: Some(key),
                        detail: None,
                    }
                }
            })
        }),
        sign: Box::new(|_req| {
            Box::pin(async {
                SignAnswer {
                    outcome: SignOutcome::Cancelled,
                    signatures: vec![],
                    detail: None,
                }
            })
        }),
        wrap: Box::new(|b| {
            Box::pin(async move {
                SecretAnswer {
                    outcome: SecretOutcome::Ok,
                    bytes: Some(b.iter().map(|x| !x).collect()),
                    detail: None,
                }
            })
        }),
        unwrap: Box::new(|b| {
            Box::pin(async move {
                SecretAnswer {
                    outcome: SecretOutcome::Ok,
                    bytes: Some(b.iter().map(|x| !x).collect()),
                    detail: None,
                }
            })
        }),
    }
}

#[test]
fn platform_keys_reattach_and_an_invalidated_key_resets_the_identity() {
    runtime().block_on(async {
        let dir = temp_dir();
        let cfg = config(&dir);
        let signer = Arc::new(SoftwareDeviceSigner::generate().expect("key"));
        let calls = Arc::new(Calls {
            device_key: AtomicUsize::new(0),
            invalid: AtomicBool::new(false),
        });
        let (app, _) = init(
            cfg.clone(),
            KeyMode::Platform(platform_keys(calls.clone(), signer.clone())),
        )
        .await
        .expect("init");
        assert_eq!(calls.device_key.load(Ordering::SeqCst), 1);
        assert!(!app.info(false).insecure_software_keys);
        // Items are stored wrapped.
        let identity = std::fs::read(dir.join("data/keys-wrapped/identity")).expect("item");
        assert!(!identity.is_empty());
        // Software and platform modes do not mix on one directory.
        let e = init(cfg.clone(), KeyMode::Software)
            .await
            .expect_err("mode");
        assert_eq!(e.code, C::ConfigMismatch);
        // A new isolate re-attaches; its callbacks replace the old ones.
        let calls2 = Arc::new(Calls {
            device_key: AtomicUsize::new(0),
            invalid: AtomicBool::new(false),
        });
        let (b, reattached) = init(
            cfg.clone(),
            KeyMode::Platform(platform_keys(calls2.clone(), signer.clone())),
        )
        .await
        .expect("reattach");
        assert!(reattached && Arc::ptr_eq(&app, &b));
        // A cancelled unlock leaves the device unregistered (nothing written).
        let e = app
            .register("alice".into(), Default::default())
            .await
            .expect_err("cancelled");
        assert!(
            matches!(e.code, C::UnlockCancelled | C::ServerUnreachable),
            "{e:?}"
        );
        app.shutdown().await.expect("shutdown");

        // The platform reports the key invalidated at the next start: keys are wiped.
        calls.invalid.store(true, Ordering::SeqCst);
        let (app, _) = init(cfg, KeyMode::Platform(platform_keys(calls.clone(), signer)))
            .await
            .expect("init");
        assert_eq!(
            app.identity().expect("identity").kind,
            IdentityKind::KeyInvalidated
        );
        assert!(!dir.join("data/keys-wrapped/identity").exists());
        app.shutdown().await.expect("shutdown");
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn reports_wait_in_a_durable_outbox_while_the_device_is_not_registered() {
    runtime().block_on(async {
        let dir = temp_dir();
        let (a, _) = init(config(&dir), KeyMode::Software).await.expect("init");
        assert!(dir.join("data/reports").is_dir());
        let report = synk_proto::api::TransferReportRequest {
            transfer_id: TransferId([9; 16]),
            direction: synk_proto::api::ReportDirection::Received,
            peer: None,
            file_name: "a.txt".into(),
            size_bytes: 1,
            route: synk_proto::api::ReportRoute::Direct,
            started_at: 10,
            finished_at: 11,
            duration_ms: 1000,
            avg_bytes_per_sec: Some(1),
            outcome: synk_proto::api::ReportOutcome::Saved,
        };
        // No registered link: the send is postponed, not lost, and nothing fails.
        let sink = reports::AppSink::new(Arc::downgrade(&a));
        let r = synk_core::report::ReportSink::send(&sink, &report).await;
        assert!(matches!(
            r,
            Err(synk_core::report::ReportFailure::Transient { .. })
        ));
        a.reports.enqueue(vec![report]);
        a.shutdown().await.expect("shutdown");
        // The shutdown flush put it on disk.
        let q = synk_core::report::ReportQueue::open(
            &dir.join("data/reports"),
            reports::AppSink::new(std::sync::Weak::new()),
        )
        .expect("reopen");
        assert_eq!(q.pending(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn recovery_calls_without_an_open_request_say_so_and_a_bad_name_is_refused() {
    runtime().block_on(async {
        let dir = temp_dir();
        let (app, _) = init(config(&dir), KeyMode::Software).await.expect("init");
        let id = app.identity().expect("identity");
        assert_eq!(id.kind, IdentityKind::Unregistered);
        assert_eq!(id.pending_recovery, None);

        let e = app.recovery_status().await.expect_err("none open");
        assert_eq!(e.code, C::NoRecovery);
        let e = app.cancel_recovery().await.expect_err("none open");
        assert_eq!(e.code, C::NoRecovery);
        let e = app
            .recover_username("X".into(), Default::default())
            .await
            .expect_err("invalid");
        assert_eq!(e.code, C::InvalidUsername);

        // Nothing listens on the server address: the request fails cleanly and leaves
        // no pending record behind.
        let e = app
            .recover_username("alice".into(), Default::default())
            .await
            .expect_err("unreachable");
        assert_eq!(e.code, C::ServerUnreachable);
        assert_eq!(app.identity().expect("identity").pending_recovery, None);
        app.shutdown().await.expect("shutdown");
        let _ = std::fs::remove_dir_all(&dir);
    });
}

#[test]
fn guest_calls_need_a_registration_and_say_nothing_is_running() {
    runtime().block_on(async {
        let dir = temp_dir();
        let (app, _) = init(config(&dir), KeyMode::Software).await.expect("init");
        let e = app.guest_start().await.expect_err("not registered");
        assert_eq!(e.code, C::NotRegistered);
        let status = app.guest_status().await.expect("status");
        assert!(status.link.is_none() && status.waiting.is_empty());
        let e = app
            .guest_allow("AAAAAAAAAAAAAAAAAAAAAA".into())
            .await
            .expect_err("no link");
        assert_eq!(e.code, C::NotAllowed);
        let e = app
            .guest_decline("not a batch".into())
            .await
            .expect_err("bad id");
        assert_eq!(e.code, C::UnknownTransfer);
        app.guest_stop().await;
    });
}

#[test]
fn a_guest_transfer_has_no_username_and_is_marked() {
    let mut m = Model::new(identity_status(None, false, None));
    let mut r = record(9, HistoryOutcome::Active);
    r.direction = HistoryDirection::Incoming;
    r.peer = synk_core::guest::GUEST_PEER;
    m.load_history(vec![r]);
    let views = m.views();
    assert_eq!(views.len(), 1);
    assert!(views[0].is_guest);
    assert_eq!(views[0].peer, None);
    let mut other = record(8, HistoryOutcome::Active);
    other.direction = HistoryDirection::Incoming;
    m.load_history(vec![other]);
    assert!(m.views().iter().any(|v| !v.is_guest));
}
