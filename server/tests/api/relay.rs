//! The relay inside the server (PROTOCOL D4, §8.2 "Relay access"), driven by real iroh
//! endpoints that may only use the relay: registered devices exchange bytes through it,
//! anything else is refused, and rotation and release take effect on live connections.

use reqwest::StatusCode;
use synk_server::db::devices::{self, RotateOutcome};
use synk_server::jobs;
use synk_server::rate_limit::Limit;
use synk_server::relay::{self, DENY_RATE_LIMITED, DENY_UNREGISTERED};

use crate::contacts::User;
use crate::live::{
    self, TestRelay, echo_through_relay, relay_connected, serve_echo, stranger_seed, wait_denied,
    wait_for, wait_online,
};
use crate::server;

const DAY: i64 = 86_400;

/// 200 KB of a pattern, so a truncated or reordered echo is noticed.
fn payload() -> Vec<u8> {
    (0..200_000u32).map(|i| (i % 251) as u8).collect()
}

#[tokio::test]
async fn registered_devices_relay_bytes_and_strangers_are_refused() {
    let srv = server!(live::tls_relay);
    let relay = TestRelay::start(&srv).await;
    assert!(relay.url.starts_with("https://"));
    assert!(
        relay.quic_port.is_some(),
        "QUIC address discovery is listening"
    );
    let a = User::new(&srv, "relayalice").await;
    let b = User::new(&srv, "relaybob").await;
    let (a_id, b_id) = (a.id(&srv).await, b.id(&srv).await);

    let ea = relay.endpoint(a.dev.transport_seed()).await;
    let eb = relay.endpoint(b.dev.transport_seed()).await;
    wait_online(&ea).await;
    wait_online(&eb).await;
    wait_for("both devices on the relay", || {
        srv.state.relay.connections_of(a_id) == 1 && srv.state.relay.connections_of(b_id) == 1
    })
    .await;

    let echo = serve_echo(eb.clone());
    let data = payload();
    assert_eq!(echo_through_relay(&ea, &eb, &relay, &data).await, data);
    tokio::time::timeout(live::WAIT, echo)
        .await
        .expect("echo ends")
        .expect("echo task");

    // A key that belongs to no device is refused, with the reason the client can show.
    let stranger = relay.endpoint(stranger_seed()).await;
    assert_eq!(wait_denied(&stranger).await, DENY_UNREGISTERED);
    assert!(!relay_connected(&stranger));
    assert_eq!(srv.state.relay.connections(), 2);
}

#[tokio::test]
async fn plain_http_relay_works_for_development_and_proxies() {
    let srv = server!(live::plain_relay);
    let relay = TestRelay::start(&srv).await;
    assert!(relay.url.starts_with("http://"));
    assert_eq!(relay.quic_port, None);
    let a = User::new(&srv, "plainalice").await;
    let b = User::new(&srv, "plainbob").await;
    let ea = relay.endpoint(a.dev.transport_seed()).await;
    let eb = relay.endpoint(b.dev.transport_seed()).await;
    wait_online(&ea).await;
    wait_online(&eb).await;
    let echo = serve_echo(eb.clone());
    let data = payload();
    assert_eq!(echo_through_relay(&ea, &eb, &relay, &data).await, data);
    let _ = tokio::time::timeout(live::WAIT, echo).await;
    let stranger = relay.endpoint(stranger_seed()).await;
    assert_eq!(wait_denied(&stranger).await, DENY_UNREGISTERED);
}

#[tokio::test]
async fn rotation_closes_the_old_key_and_admits_the_new_one() {
    let srv = server!(live::tls_relay);
    let relay = TestRelay::start(&srv).await;
    let mut a = User::new(&srv, "rotaterelay").await;
    let id = a.id(&srv).await;
    let old = relay.endpoint(a.dev.transport_seed()).await;
    wait_online(&old).await;
    wait_for("old key connected", || {
        srv.state.relay.connections_of(id) == 1
    })
    .await;

    a.dev.new_transport_key();
    let r = a.dev.rotate(&srv, a.s(), a.dev.cert(2)).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.body);

    // The live connection with the old key is closed at once, and it cannot come back.
    wait_for("old connection closed", || {
        srv.state.relay.connections_of(id) == 0
    })
    .await;
    assert_eq!(wait_denied(&old).await, DENY_UNREGISTERED);

    let new = relay.endpoint(a.dev.transport_seed()).await;
    wait_online(&new).await;
    wait_for("new key connected", || {
        srv.state.relay.connections_of(id) == 1
    })
    .await;
}

#[tokio::test]
async fn released_device_is_disconnected_and_refused() {
    let srv = server!(live::tls_relay);
    let relay = TestRelay::start(&srv).await;
    let a = User::new(&srv, "releaserelay").await;
    let id = a.id(&srv).await;
    let ep = relay.endpoint(a.dev.transport_seed()).await;
    wait_online(&ep).await;
    wait_for("connected", || srv.state.relay.connections_of(id) == 1).await;

    srv.clock.advance(91 * DAY);
    let report = jobs::run_once(&srv.state).await.expect("maintenance");
    assert_eq!(report.released, 1);

    wait_for("released device disconnected", || {
        srv.state.relay.connections_of(id) == 0
    })
    .await;
    assert_eq!(wait_denied(&ep).await, DENY_UNREGISTERED);
    assert!(!relay_connected(&ep));
}

#[tokio::test]
async fn audit_closes_connections_whose_key_is_no_longer_current() {
    let srv = server!(live::tls_relay);
    let relay = TestRelay::start(&srv).await;
    let mut a = User::new(&srv, "auditrelay").await;
    let id = a.id(&srv).await;
    let ep = relay.endpoint(a.dev.transport_seed()).await;
    wait_online(&ep).await;
    wait_for("connected", || srv.state.relay.connections_of(id) == 1).await;
    assert_eq!(relay::audit_once(&srv.state).await, 0, "current key stays");

    // A rotation stored without the route's revocation, as when a connect with the old
    // key races the rotation: the audit catches it.
    a.dev.new_transport_key();
    let outcome = devices::rotate(
        &srv.state.db,
        id,
        &a.dev.cert(2),
        &synk_server::auth::token_hash(a.s()),
    )
    .await
    .expect("rotate");
    assert!(matches!(outcome, RotateOutcome::Done { .. }), "{outcome:?}");
    assert_eq!(srv.state.relay.connections_of(id), 1);
    assert_eq!(relay::audit_once(&srv.state).await, 1);
    wait_for("stale connection closed", || {
        srv.state.relay.connections_of(id) == 0
    })
    .await;
    assert_eq!(wait_denied(&ep).await, DENY_UNREGISTERED);
}

#[tokio::test]
async fn connection_attempts_are_rate_limited_per_key() {
    let srv = server!(|c| {
        live::tls_relay(c);
        c.rate_limits.relay_connect_key = Limit::per_minute(1);
    });
    let relay = TestRelay::start(&srv).await;
    let a = User::new(&srv, "ratedrelay").await;
    let first = relay.endpoint(a.dev.transport_seed()).await;
    wait_online(&first).await;
    first.close().await;
    // The fake clock does not move, so the window stays full.
    let second = relay.endpoint(a.dev.transport_seed()).await;
    assert_eq!(wait_denied(&second).await, DENY_RATE_LIMITED);
}
