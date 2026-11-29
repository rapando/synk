//! Username recovery against the real server (`docs/PROTOCOL.md` §8): a device whose
//! key is gone asks for its username, the administrator decides (here through the
//! server's database layer, as the dashboard does), the new key logs in.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use synk_core::link::{LinkError, ServerLink};
use synk_core::{DeviceDescriptor, KeyStore, RecoveryOutcome, SecretStore, SoftwareDeviceSigner};
use synk_link_tests::{Device, TestServer, link_config, server};
use synk_server::db::recovery::{Approval, approve, reject};

fn phone(id: &str) -> DeviceDescriptor {
    DeviceDescriptor {
        platform: "android".into(),
        stable_id: id.into(),
        model: "Pixel 8".into(),
        os: "Android 15".into(),
        name: "Sam's phone".into(),
    }
}

/// The same data directory after an app restart: a new key store and link.
fn restart(d: &Device, srv: &TestServer) -> ServerLink {
    let secrets: Arc<dyn SecretStore> = d.secrets.clone();
    let signer = Arc::new(SoftwareDeviceSigner::load_or_create(secrets.as_ref()).unwrap());
    let keys = KeyStore::open(secrets, signer).unwrap();
    ServerLink::open(link_config(&srv.base(), &srv.relay_url(), &d.dir.0), keys)
        .unwrap()
        .0
}

async fn decide(srv: &TestServer, d: &Device, approve_it: bool) {
    let id = d.link.pending_recovery().expect("open request").recovery_id;
    srv.run(move |state| async move {
        let now = state.clock.now();
        if approve_it {
            assert!(matches!(
                approve(&state.db, &id, now).await.unwrap(),
                Approval::Approved(_)
            ));
        } else {
            assert!(reject(&state.db, &id, now).await.unwrap());
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_approved_recovery_gives_the_username_to_the_new_device_key() {
    let srv = server!();
    let old = Device::new("alice", &srv.base(), &srv.relay_url());
    old.link
        .register("alice", &phone("android-id-1"))
        .await
        .unwrap();
    // The data was wiped: a new state directory, a new device key.
    let new = Device::new("alice-new", &srv.base(), &srv.relay_url());
    let new_device_key = new.link.keys().device_key();
    assert_ne!(new_device_key, old.link.keys().device_key());

    let pending = new
        .link
        .recover_start("alice", &phone("android-id-1"))
        .await
        .expect("request");
    assert_eq!(pending.username.as_str(), "alice");
    assert!(!new.link.keys().is_registered());
    // A second request or a registration is refused while one is open.
    assert!(matches!(
        new.link
            .recover_start("alice", &phone("android-id-1"))
            .await,
        Err(LinkError::RecoveryPending(_))
    ));
    assert!(matches!(
        new.link.register("other", &phone("android-id-1")).await,
        Err(LinkError::RecoveryPending(_))
    ));
    assert_eq!(
        new.link.recover_status().await.unwrap(),
        RecoveryOutcome::Pending
    );

    // The request survives an app restart.
    let again = restart(&new, &srv);
    assert_eq!(again.pending_recovery(), Some(pending.clone()));
    again.shutdown().await;

    decide(&srv, &new, true).await;
    let name = match new.link.recover_status().await.unwrap() {
        RecoveryOutcome::Approved(n) => n,
        other => panic!("not approved: {other:?}"),
    };
    assert_eq!(name.as_str(), "alice");
    assert!(new.link.keys().is_registered());
    assert_eq!(new.link.keys().username(), Some(name));
    assert_eq!(new.link.pending_recovery(), None);
    assert_eq!(new.link.keys().device_key(), new_device_key);
    new.link.login().await.expect("normal login works");

    // The old device no longer works.
    old.link.login().await.expect_err("old keys are gone");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rejected_and_cancelled_requests_clear_and_replace_the_unused_keys() {
    let srv = server!();
    let owner = Device::new("bob", &srv.base(), &srv.relay_url());
    owner.register().await;

    let d = Device::new("bob-new", &srv.base(), &srv.relay_url());
    let first_keys = d.link.keys().transport_key().unwrap();
    d.link.recover_start("bob", &phone("x")).await.unwrap();
    decide(&srv, &d, false).await;
    assert_eq!(
        d.link.recover_status().await.unwrap(),
        RecoveryOutcome::Rejected
    );
    assert_eq!(d.link.pending_recovery(), None);
    assert_ne!(d.link.keys().transport_key().unwrap(), first_keys);
    assert!(matches!(
        d.link.recover_status().await,
        Err(LinkError::NoRecovery)
    ));

    // Ask again, then withdraw.
    d.link.recover_start("bob", &phone("x")).await.unwrap();
    assert_eq!(
        d.link.recover_cancel().await.unwrap(),
        RecoveryOutcome::Closed
    );
    assert_eq!(d.link.pending_recovery(), None);
    // The owner is untouched.
    owner.link.login().await.expect("owner still logs in");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recovering_a_name_nobody_has_says_so() {
    let srv = server!();
    let d = Device::new("carol", &srv.base(), &srv.relay_url());
    assert_eq!(
        d.link.recover_start("nobody.here", &phone("x")).await.err(),
        Some(LinkError::UsernameNotTaken("nobody.here".into()))
    );
    assert_eq!(d.link.pending_recovery(), None);
    // Nothing was stored: registering still works.
    d.link
        .register("nobody.here", &phone("x"))
        .await
        .expect("register instead");
}
