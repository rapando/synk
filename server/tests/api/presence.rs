//! Presence (PROTOCOL §8.2 "Presence"): online exactly while the device holds a relay
//! connection, the published address reaches connected contacts only, and every
//! non-contact gets the same 404 as an unknown key.

use reqwest::StatusCode;
use synk_proto::api::{
    ApiErrorCode, PROTOCOL_HEADER, PeerAddr, PresenceResponse, PublishPresenceRequest, paths,
};
use synk_proto::identity::DeviceKey;
use synk_server::rate_limit::Limit;

use crate::contacts::User;
use crate::live::{self, PUBLIC_RELAY_URL, TestRelay, wait_online};
use crate::server;
use crate::support::{Resp, TestDevice, TestServer};

/// `a` and `b`, connected by mutual add.
pub async fn pair(srv: &TestServer, a: &'static str, b: &'static str) -> (User, User) {
    let ua = User::new(srv, a).await;
    let ub = User::new(srv, b).await;
    ua.add_ok(srv, b).await;
    ub.add_ok(srv, a).await;
    (ua, ub)
}

/// `GET /v1/presence/{key}` as `viewer`.
pub async fn get(srv: &TestServer, viewer: &User, key: &DeviceKey) -> Resp {
    let path = paths::CONTACT_PRESENCE.replace("{device_key}", &key.to_base64());
    srv.get(&path, viewer.s()).await
}

/// `PUT /v1/presence` as `user` (no session if `None`).
pub async fn put(srv: &TestServer, user: Option<&User>, addr: &PeerAddr) -> Resp {
    let mut req = srv
        .http
        .put(format!("{}{}", srv.base, paths::PRESENCE))
        .header(PROTOCOL_HEADER, "1")
        .json(&PublishPresenceRequest { addr: addr.clone() });
    if let Some(u) = user {
        req = req.bearer_auth(u.s().to_base64());
    }
    let res = req.send().await.expect("request");
    Resp {
        status: res.status(),
        headers: res.headers().clone(),
        body: res.bytes().await.expect("body").to_vec(),
    }
}

/// An address for `user`'s current transport key.
pub fn addr_of(user: &User, direct: &str) -> PeerAddr {
    PeerAddr {
        transport_key: user.dev.transport_key(),
        relay_url: Some("https://relay.example/".into()),
        direct_addrs: vec![direct.into()],
    }
}

/// What presence reports for an online device without a published address.
pub fn relay_only(user: &User) -> PeerAddr {
    PeerAddr {
        transport_key: user.dev.transport_key(),
        relay_url: Some(PUBLIC_RELAY_URL.into()),
        direct_addrs: vec![],
    }
}

/// Polls `viewer`'s view of `user` until `online` matches.
pub async fn wait_presence(
    srv: &TestServer,
    viewer: &User,
    user: &User,
    online: bool,
) -> PresenceResponse {
    tokio::time::timeout(live::WAIT, async {
        loop {
            let p: PresenceResponse = get(srv, viewer, &user.dev.device_key()).await.ok();
            if p.online == online {
                return p;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("presence changes")
}

#[tokio::test]
async fn online_follows_the_relay_connection_and_contacts_see_the_address() {
    let srv = server!(live::tls_relay);
    let relay = TestRelay::start(&srv).await;
    let (a, b) = pair(&srv, "presalice", "presbob").await;

    let p: PresenceResponse = get(&srv, &b, &a.dev.device_key()).await.ok();
    assert_eq!(
        p,
        PresenceResponse {
            device_key: a.dev.device_key(),
            online: false,
            addr: None,
        }
    );

    let ep = relay.endpoint(a.dev.transport_seed()).await;
    wait_online(&ep).await;
    // Online without a published address: reachable through the relay by its key.
    let p = wait_presence(&srv, &b, &a, true).await;
    assert_eq!(p.addr, Some(relay_only(&a)));

    let addr = addr_of(&a, "192.0.2.1:4433");
    assert_eq!(
        put(&srv, Some(&a), &addr).await.status,
        StatusCode::NO_CONTENT
    );
    let p: PresenceResponse = get(&srv, &b, &a.dev.device_key()).await.ok();
    assert_eq!(p.addr, Some(addr.clone()));
    // A newer address replaces it.
    let newer = addr_of(&a, "198.51.100.7:5000");
    assert_eq!(
        put(&srv, Some(&a), &newer).await.status,
        StatusCode::NO_CONTENT
    );
    let p: PresenceResponse = get(&srv, &b, &a.dev.device_key()).await.ok();
    assert_eq!(p.addr, Some(newer));

    ep.close().await;
    let p = wait_presence(&srv, &b, &a, false).await;
    assert_eq!(p.addr, None, "no address while offline");
}

#[tokio::test]
async fn non_contacts_get_the_same_404_as_an_unknown_key() {
    let srv = server!(live::tls_relay);
    let relay = TestRelay::start(&srv).await;
    let (a, b) = pair(&srv, "hidalice", "hidbob").await;
    let stranger = User::new(&srv, "hidstranger").await;
    // One-sided adds, in both directions: neither reveals presence.
    let adder = User::new(&srv, "hidadder").await;
    adder.add_ok(&srv, "hidalice").await;
    let added = User::new(&srv, "hidadded").await;
    a.add_ok(&srv, "hidadded").await;

    let ep = relay.endpoint(a.dev.transport_seed()).await;
    wait_online(&ep).await;
    wait_presence(&srv, &b, &a, true).await;

    let key = a.dev.device_key();
    let unknown = get(&srv, &stranger, &TestDevice::new().device_key()).await;
    unknown.assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
    let refusals = [
        ("stranger", get(&srv, &stranger, &key).await),
        ("one-sided adder", get(&srv, &adder, &key).await),
        ("one-sided target", get(&srv, &added, &key).await),
        ("self", get(&srv, &a, &key).await),
        (
            "malformed key",
            srv.get("/v1/presence/not-a-device-key", stranger.s()).await,
        ),
    ];
    for (who, r) in refusals {
        assert_eq!(
            (r.status, &r.body),
            (unknown.status, &unknown.body),
            "{who} must look like an unknown key"
        );
    }
    // The connected contact does see it.
    let p: PresenceResponse = get(&srv, &b, &key).await.ok();
    assert!(p.online);
}

#[tokio::test]
async fn an_address_published_before_coming_online_is_used_and_rotation_drops_it() {
    let srv = server!(live::tls_relay);
    let relay = TestRelay::start(&srv).await;
    let (mut a, b) = pair(&srv, "earlyalice", "earlybob").await;

    let addr = addr_of(&a, "192.0.2.9:4433");
    assert_eq!(
        put(&srv, Some(&a), &addr).await.status,
        StatusCode::NO_CONTENT
    );
    let p: PresenceResponse = get(&srv, &b, &a.dev.device_key()).await.ok();
    assert!(!p.online && p.addr.is_none(), "not served while offline");

    let ep = relay.endpoint(a.dev.transport_seed()).await;
    wait_online(&ep).await;
    let p = wait_presence(&srv, &b, &a, true).await;
    assert_eq!(p.addr, Some(addr));

    // Rotation: the old key's connection and address go; the new key comes online
    // without an address until it publishes one.
    a.dev.new_transport_key();
    let r = a.dev.rotate(&srv, a.s(), a.dev.cert(2)).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    wait_presence(&srv, &b, &a, false).await;
    let ep2 = relay.endpoint(a.dev.transport_seed()).await;
    wait_online(&ep2).await;
    let p = wait_presence(&srv, &b, &a, true).await;
    assert_eq!(p.addr, Some(relay_only(&a)));
    drop(ep);
}

#[tokio::test]
async fn publish_checks_the_key_the_shape_and_the_session() {
    let srv = server!();
    let (a, b) = pair(&srv, "pubalice", "pubbob").await;
    // Someone else's transport key.
    let mut wrong = addr_of(&a, "192.0.2.1:1");
    wrong.transport_key = b.dev.transport_key();
    put(&srv, Some(&a), &wrong)
        .await
        .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
    for bad in [
        addr_of(&a, "relay.example:4433"),
        PeerAddr {
            relay_url: Some("ftp://relay.example".into()),
            ..addr_of(&a, "192.0.2.1:1")
        },
        PeerAddr {
            direct_addrs: vec!["192.0.2.1:1".into(); 33],
            ..addr_of(&a, "192.0.2.1:1")
        },
    ] {
        put(&srv, Some(&a), &bad)
            .await
            .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
    }
    put(&srv, None, &addr_of(&a, "192.0.2.1:1"))
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
    let r = put(&srv, Some(&a), &addr_of(&a, "192.0.2.1:1")).await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn presence_lookups_are_rate_limited() {
    let srv = server!(|c| c.rate_limits.presence_get_device = Limit::per_minute(2));
    let (a, b) = pair(&srv, "ratealice", "ratebob").await;
    for _ in 0..2 {
        get(&srv, &b, &a.dev.device_key())
            .await
            .ok::<PresenceResponse>();
    }
    let r = get(&srv, &b, &a.dev.device_key()).await;
    r.assert_err(StatusCode::TOO_MANY_REQUESTS, ApiErrorCode::RateLimited);
    // Per device: a's lookups are counted separately.
    get(&srv, &a, &b.dev.device_key())
        .await
        .ok::<PresenceResponse>();
}
