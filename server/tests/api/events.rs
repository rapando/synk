//! Server events over `GET /v1/events` (PROTOCOL §8.2 "Events"): the snapshot first,
//! presence and contact events only to the right devices, session checks, and a slow
//! client that cannot hold anyone else up.

use std::time::Duration;

use reqwest::StatusCode;
use synk_proto::api::{
    ApiErrorCode, CreateInviteResponse, PeerAddr, PresenceResponse, ServerEvent, SessionResponse,
    event_close, paths,
};
use synk_proto::identity::TransportKey;
use synk_proto::ids::SessionToken;
use synk_server::jobs;

use crate::contacts::User;
use crate::live::{self, EventClient, Next, TestRelay, wait_online};
use crate::presence::{addr_of, pair, put, relay_only};
use crate::server;

const DAY: i64 = 86_400;
/// How long "nothing arrives" is watched for.
const QUIET: Duration = Duration::from_millis(400);

fn snapshot(entries: Vec<PresenceResponse>) -> ServerEvent {
    ServerEvent::PresenceSnapshot { contacts: entries }
}

fn offline(user: &User) -> PresenceResponse {
    PresenceResponse {
        device_key: user.dev.device_key(),
        online: false,
        addr: None,
    }
}

#[tokio::test]
async fn presence_events_reach_only_connected_contacts() {
    let srv = server!(live::tls_relay);
    let relay = TestRelay::start(&srv).await;
    let (a, b) = pair(&srv, "evalice", "evbob").await;
    let stranger = User::new(&srv, "evstranger").await;
    let adder = User::new(&srv, "evadder").await;
    adder.add_ok(&srv, "evalice").await;

    let (mut eb, first) = EventClient::connect_ok(&srv, b.s()).await;
    assert_eq!(first, snapshot(vec![offline(&a)]));
    let (mut es, first) = EventClient::connect_ok(&srv, stranger.s()).await;
    assert_eq!(first, snapshot(vec![]));
    let (mut ed, first) = EventClient::connect_ok(&srv, adder.s()).await;
    assert_eq!(first, snapshot(vec![]), "a one-sided add shows nothing");
    let (mut ea, first) = EventClient::connect_ok(&srv, a.s()).await;
    assert_eq!(first, snapshot(vec![offline(&b)]));

    let ep = relay.endpoint(a.dev.transport_seed()).await;
    wait_online(&ep).await;
    assert_eq!(
        eb.event().await,
        ServerEvent::ContactOnline {
            device_key: a.dev.device_key(),
            addr: relay_only(&a),
        }
    );
    let addr = addr_of(&a, "192.0.2.4:4433");
    assert_eq!(
        put(&srv, Some(&a), &addr).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        eb.event().await,
        ServerEvent::ContactOnline {
            device_key: a.dev.device_key(),
            addr,
        }
    );
    ep.close().await;
    assert_eq!(
        eb.event().await,
        ServerEvent::ContactOffline {
            device_key: a.dev.device_key(),
        }
    );
    // Nobody else heard anything (not even the device itself).
    es.quiet(QUIET).await;
    ed.quiet(QUIET).await;
    ea.quiet(QUIET).await;
}

#[tokio::test]
async fn the_snapshot_lists_online_contacts_with_their_address() {
    let srv = server!(live::tls_relay);
    let relay = TestRelay::start(&srv).await;
    let (a, b) = pair(&srv, "snapalice", "snapbob").await;
    let c = User::new(&srv, "snapcarol").await;
    c.add_ok(&srv, "snapbob").await;
    b.add_ok(&srv, "snapcarol").await;
    let ep = relay.endpoint(a.dev.transport_seed()).await;
    wait_online(&ep).await;
    let addr = addr_of(&a, "192.0.2.5:4433");
    crate::presence::wait_presence(&srv, &b, &a, true).await;
    assert_eq!(
        put(&srv, Some(&a), &addr).await.status,
        StatusCode::NO_CONTENT
    );

    let (_eb, first) = EventClient::connect_ok(&srv, b.s()).await;
    let ServerEvent::PresenceSnapshot { mut contacts } = first else {
        panic!("snapshot first");
    };
    contacts.sort_by_key(|p| p.online);
    assert_eq!(
        contacts,
        vec![
            offline(&c),
            PresenceResponse {
                device_key: a.dev.device_key(),
                online: true,
                addr: Some(addr),
            },
        ]
    );
}

#[tokio::test]
async fn contact_connected_and_removed_reach_both_sides() {
    let srv = server!(live::tls_relay);
    let relay = TestRelay::start(&srv).await;
    let a = User::new(&srv, "conalice").await;
    let b = User::new(&srv, "conbob").await;
    let (mut ea, _) = EventClient::connect_ok(&srv, a.s()).await;
    let (mut eb, _) = EventClient::connect_ok(&srv, b.s()).await;

    // A one-sided add: nothing.
    a.add_ok(&srv, "conbob").await;
    ea.quiet(QUIET).await;
    eb.quiet(QUIET).await;

    // Mutual add: both learn the other.
    b.add_ok(&srv, "conalice").await;
    let ServerEvent::ContactConnected { contact } = ea.event().await else {
        panic!("contact connected");
    };
    assert_eq!(contact.device_key, b.dev.device_key());
    let ServerEvent::ContactConnected { contact } = eb.event().await else {
        panic!("contact connected");
    };
    assert_eq!(contact.device_key, a.dev.device_key());

    // Removed by one side: both are told.
    assert_eq!(
        a.remove(&srv, "conbob").await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        ea.event().await,
        ServerEvent::ContactRemoved {
            device_key: b.dev.device_key()
        }
    );
    assert_eq!(
        eb.event().await,
        ServerEvent::ContactRemoved {
            device_key: a.dev.device_key()
        }
    );

    // Invite accept, with the inviter online: the accepter also gets its presence.
    let ep = relay.endpoint(a.dev.transport_seed()).await;
    wait_online(&ep).await;
    let invite: CreateInviteResponse = a.invite(&srv).await;
    b.accept(&srv, &invite.token)
        .await
        .ok::<serde_json::Value>();
    let ServerEvent::ContactConnected { contact } = ea.event().await else {
        panic!("contact connected");
    };
    assert_eq!(contact.username.as_str(), "conbob");
    let ServerEvent::ContactConnected { contact } = eb.event().await else {
        panic!("contact connected");
    };
    assert_eq!(contact.username.as_str(), "conalice");
    assert_eq!(
        eb.event().await,
        ServerEvent::ContactOnline {
            device_key: a.dev.device_key(),
            addr: relay_only(&a),
        }
    );
    ea.quiet(QUIET).await;
}

#[tokio::test]
async fn certificate_rotation_is_announced_to_contacts() {
    let srv = server!();
    let (mut a, b) = pair(&srv, "certalice", "certbob").await;
    let stranger = User::new(&srv, "certstranger").await;
    let (mut eb, _) = EventClient::connect_ok(&srv, b.s()).await;
    let (mut es, _) = EventClient::connect_ok(&srv, stranger.s()).await;
    a.dev.new_transport_key();
    let cert = a.dev.cert(2);
    let r = a.dev.rotate(&srv, a.s(), cert.clone()).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(eb.event().await, ServerEvent::ContactCertRotated { cert });
    es.quiet(QUIET).await;
}

#[tokio::test]
async fn release_tells_former_contacts() {
    let srv = server!();
    let (a, b) = pair(&srv, "relalice", "relbob").await;
    srv.clock.advance(91 * DAY);
    // Bob logs in (so only Alice is released) and listens.
    let login: SessionResponse = b.dev.login(&srv).await.ok();
    let (mut eb, first) = EventClient::connect_ok(&srv, &login.session).await;
    assert_eq!(first, snapshot(vec![offline(&a)]));
    let report = jobs::run_once(&srv.state).await.expect("maintenance");
    assert_eq!(report.released, 1);
    assert_eq!(
        eb.event().await,
        ServerEvent::ContactRemoved {
            device_key: a.dev.device_key()
        }
    );
}

#[tokio::test]
async fn sessions_are_required_and_checked_while_connected() {
    let srv = server!(|c| c.presence.ping_interval = Duration::from_millis(200));
    let a = User::new(&srv, "sessalice").await;

    assert_eq!(EventClient::connect(&srv, None).await.err(), Some(401));
    let bogus = SessionToken([7; 32]);
    assert_eq!(
        EventClient::connect(&srv, Some(&bogus)).await.err(),
        Some(401)
    );

    // A plain GET (no upgrade) is a bad request.
    srv.get(paths::EVENTS, a.s())
        .await
        .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);

    // The session expires while connected: closed with SESSION_ENDED.
    let (mut ea, _) = EventClient::connect_ok(&srv, a.s()).await;
    srv.clock.advance(13 * 3600);
    assert_eq!(ea.closed().await, Some(event_close::SESSION_ENDED));
    // And it cannot reconnect with it.
    assert_eq!(
        EventClient::connect(&srv, Some(a.s())).await.err(),
        Some(401)
    );
}

#[tokio::test]
async fn a_newer_connection_replaces_the_oldest() {
    let srv = server!(|c| c.presence.events_per_device = 2);
    let a = User::new(&srv, "manyalice").await;
    let (mut first, _) = EventClient::connect_ok(&srv, a.s()).await;
    let (_second, _) = EventClient::connect_ok(&srv, a.s()).await;
    let (_third, _) = EventClient::connect_ok(&srv, a.s()).await;
    assert_eq!(first.closed().await, Some(event_close::REPLACED));
}

#[tokio::test]
async fn a_slow_client_is_dropped_without_holding_up_others() {
    let srv = server!(|c| {
        c.presence.event_queue = 8;
        c.presence.write_timeout = Duration::from_secs(2);
    });
    let b = User::new(&srv, "slowbob").await;
    let b_id = b.id(&srv).await;
    // Two connections of the same device: one never reads, one reads everything.
    let (mut slow, _) = EventClient::connect_ok(&srv, b.s()).await;
    let (mut fast, _) = EventClient::connect_ok(&srv, b.s()).await;

    // Large events (~150 KB of JSON each), so the slow client's socket buffers fill.
    let entry = PresenceResponse {
        device_key: b.dev.device_key(),
        online: true,
        addr: Some(PeerAddr {
            transport_key: TransportKey([9; 32]),
            relay_url: Some("https://relay.example/".into()),
            direct_addrs: vec!["[2001:db8::1234:5678]:65535".into(); 32],
        }),
    };
    let big = snapshot(vec![entry; 120]);
    let rounds = 400;
    for _ in 0..rounds {
        srv.state.events.publish_to(b_id, big.clone());
        // The fast client gets every event promptly, whatever the slow one does.
        match fast.next_within(live::WAIT).await {
            Next::Event(e) => assert_eq!(*e, big),
            other => panic!("fast client: {other:?}"),
        }
    }
    // The slow one was cut off: closed as too slow, or dropped when a write timed out.
    let code = slow.closed().await;
    assert!(
        matches!(code, Some(event_close::TOO_SLOW) | None),
        "slow client closed with {code:?}"
    );
    // The fast one is still served.
    srv.state.events.publish_to(
        b_id,
        ServerEvent::ContactOffline {
            device_key: b.dev.device_key(),
        },
    );
    assert!(matches!(
        fast.event().await,
        ServerEvent::ContactOffline { .. }
    ));
}
