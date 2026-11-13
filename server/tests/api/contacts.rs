//! Contacts: one-sided adds reveal nothing, mutual adds connect, remove, rate limits,
//! and released devices.

use reqwest::StatusCode;
use synk_proto::api::{
    AddContactRequest, AddContactResponse, ApiErrorCode, ContactList, ContactState,
    CreateInviteResponse, InviteList, InviteTokenRequest, RemoveContactRequest, SessionResponse,
    paths,
};
use synk_proto::ids::{InviteToken, SessionToken};
use synk_proto::username::Username;
use synk_server::db::contacts;
use synk_server::jobs;
use synk_server::rate_limit::Limit;

use crate::server;
use crate::support::{Resp, TestDevice, TestServer};

const DAY: i64 = 86_400;

/// A registered device with a session.
pub struct User {
    pub dev: TestDevice,
    pub reg: SessionResponse,
    pub name: &'static str,
}

impl User {
    pub async fn new(srv: &TestServer, name: &'static str) -> Self {
        let dev = TestDevice::new();
        let reg = dev.register_ok(srv, name).await;
        Self { dev, reg, name }
    }

    pub fn s(&self) -> &SessionToken {
        &self.reg.session
    }

    pub async fn id(&self, srv: &TestServer) -> i64 {
        device_id(srv, self.name).await.expect("active device")
    }

    pub async fn add(&self, srv: &TestServer, name: &str) -> Resp {
        let req = AddContactRequest {
            username: Username::parse(name).expect("username"),
        };
        srv.post(paths::CONTACTS, Some(&req), Some(self.s())).await
    }

    pub async fn add_ok(&self, srv: &TestServer, name: &str) -> AddContactResponse {
        self.add(srv, name).await.ok()
    }

    pub async fn list(&self, srv: &TestServer) -> ContactList {
        srv.get(paths::CONTACTS, self.s()).await.ok()
    }

    pub async fn remove(&self, srv: &TestServer, name: &str) -> Resp {
        let req = RemoveContactRequest {
            username: Username::parse(name).expect("username"),
        };
        srv.post(paths::CONTACT_REMOVE, Some(&req), Some(self.s()))
            .await
    }

    pub async fn invite(&self, srv: &TestServer) -> CreateInviteResponse {
        srv.post::<()>(paths::INVITES, None, Some(self.s()))
            .await
            .ok()
    }

    pub async fn invites(&self, srv: &TestServer) -> InviteList {
        srv.get(paths::INVITES, self.s()).await.ok()
    }

    pub async fn preview(&self, srv: &TestServer, token: &InviteToken) -> Resp {
        let req = InviteTokenRequest { token: *token };
        srv.post(paths::INVITE_PREVIEW, Some(&req), Some(self.s()))
            .await
    }

    pub async fn accept(&self, srv: &TestServer, token: &InviteToken) -> Resp {
        let req = InviteTokenRequest { token: *token };
        srv.post(paths::INVITE_ACCEPT, Some(&req), Some(self.s()))
            .await
    }

    /// Asserts this user's contact list is exactly `connected` (by name) and `waiting`.
    pub async fn assert_list(&self, srv: &TestServer, connected: &[&str], waiting: &[&str]) {
        let l = self.list(srv).await;
        let c: Vec<&str> = l.contacts.iter().map(|c| c.username.as_str()).collect();
        let w: Vec<&str> = l.waiting.iter().map(|w| w.username.as_str()).collect();
        assert_eq!(
            (c.as_slice(), w.as_slice()),
            (connected, waiting),
            "@{}",
            self.name
        );
    }
}

pub async fn device_id(srv: &TestServer, name: &str) -> Option<i64> {
    sqlx::query_scalar("SELECT id FROM devices WHERE username = $1 AND released_at IS NULL")
        .bind(name)
        .fetch_optional(&srv.state.db)
        .await
        .expect("query")
}

pub async fn connected(srv: &TestServer, a: &User, b: &User) -> bool {
    let (x, y) = (a.id(srv).await, b.id(srv).await);
    let ab = contacts::are_connected(&srv.state.db, x, y)
        .await
        .expect("query");
    let ba = contacts::are_connected(&srv.state.db, y, x)
        .await
        .expect("query");
    assert_eq!(ab, ba, "are_connected must be symmetric");
    ab
}

#[tokio::test]
async fn one_sided_add_reveals_nothing_to_the_target() {
    let srv = server!();
    let a = User::new(&srv, "alice").await;
    let b = User::new(&srv, "bob").await;

    let r = a.add_ok(&srv, "bob").await;
    assert_eq!(r.state, ContactState::Waiting);
    assert_eq!(r.contact, None);

    a.assert_list(&srv, &[], &["bob"]).await;
    // Bob sees nothing anywhere: no contact, no waiting entry, no invite.
    b.assert_list(&srv, &[], &[]).await;
    assert!(b.invites(&srv).await.invites.is_empty());
    assert!(!connected(&srv, &a, &b).await);
    let bob_contacts = contacts::connected_contacts_of(&srv.state.db, b.id(&srv).await)
        .await
        .expect("query");
    assert!(bob_contacts.is_empty());
}

#[tokio::test]
async fn add_of_unknown_username_is_indistinguishable() {
    let srv = server!();
    let a = User::new(&srv, "alice").await;
    let _b = User::new(&srv, "bob").await;

    let real = a.add(&srv, "bob").await;
    let ghost = a.add(&srv, "ghost").await;
    assert_eq!(real.status, StatusCode::OK);
    assert_eq!(ghost.status, real.status);
    assert_eq!(ghost.body, real.body, "identical bodies");
    let headers = |r: &Resp| {
        let mut h: Vec<(String, String)> = r
            .headers
            .iter()
            .filter(|(k, _)| *k != "date")
            .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_owned()))
            .collect();
        h.sort();
        h
    };
    assert_eq!(headers(&ghost), headers(&real));

    // The waiting list shows both the same way.
    let l = a.list(&srv).await;
    assert!(l.contacts.is_empty());
    let names: Vec<&str> = l.waiting.iter().map(|w| w.username.as_str()).collect();
    assert_eq!(names.len(), 2);
    assert!(names.contains(&"bob") && names.contains(&"ghost"));
    let json = serde_json::to_value(&l).expect("json");
    for w in json["waiting"].as_array().expect("array") {
        let keys: Vec<&String> = w.as_object().expect("object").keys().collect();
        assert_eq!(keys, ["since", "username"]);
    }
}

#[tokio::test]
async fn mutual_add_connects_with_pinned_keys() {
    let srv = server!();
    let a = User::new(&srv, "alice").await;
    let b = User::new(&srv, "bob").await;

    assert_eq!(a.add_ok(&srv, "bob").await.state, ContactState::Waiting);
    srv.clock.advance(10);
    let r = b.add_ok(&srv, "alice").await;
    assert_eq!(r.state, ContactState::Connected);
    let c = r.contact.expect("contact");
    assert_eq!(c.username.as_str(), "alice");
    assert_eq!(c.device_key, a.dev.device_key());
    assert_eq!(c.cert, a.reg.cert);

    let la = a.list(&srv).await;
    assert!(la.waiting.is_empty());
    assert_eq!(la.contacts.len(), 1);
    assert_eq!(la.contacts[0].username.as_str(), "bob");
    assert_eq!(la.contacts[0].device_key, b.dev.device_key());
    assert_eq!(la.contacts[0].cert, b.reg.cert);
    let lb = b.list(&srv).await;
    assert!(lb.waiting.is_empty());
    assert_eq!(lb.contacts, vec![c.clone()]);
    assert_eq!(la.contacts[0].since, c.since);
    assert!(connected(&srv, &a, &b).await);

    // A rotated certificate shows up in the list.
    let mut rotated = a.dev.duplicate();
    rotated.new_transport_key();
    let cert2 = rotated.cert(2);
    let res = a.dev.rotate(&srv, a.s(), cert2.clone()).await;
    assert_eq!(res.status, StatusCode::NO_CONTENT);
    let lb = b.list(&srv).await;
    assert_eq!(lb.contacts[0].cert, cert2);
    assert_eq!(lb.contacts[0].device_key, a.dev.device_key());
}

#[tokio::test]
async fn re_add_is_idempotent() {
    let srv = server!();
    let a = User::new(&srv, "alice").await;
    let b = User::new(&srv, "bob").await;

    for _ in 0..3 {
        assert_eq!(a.add_ok(&srv, "bob").await.state, ContactState::Waiting);
    }
    a.assert_list(&srv, &[], &["bob"]).await;
    let first = b.add_ok(&srv, "alice").await;
    assert_eq!(first.state, ContactState::Connected);
    for u in [&a, &b] {
        let other = if u.name == "alice" { "bob" } else { "alice" };
        let r = u.add_ok(&srv, other).await;
        assert_eq!(r.state, ContactState::Connected);
        assert_eq!(r.contact.expect("contact").username.as_str(), other);
        u.assert_list(&srv, &[other], &[]).await;
    }
    let edges: i64 = sqlx::query_scalar("SELECT count(*) FROM contact_edges")
        .fetch_one(&srv.state.db)
        .await
        .expect("count");
    assert_eq!(edges, 2);
}

#[tokio::test]
async fn self_add_is_rejected() {
    let srv = server!();
    let a = User::new(&srv, "alice").await;
    a.add(&srv, "alice")
        .await
        .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
    a.assert_list(&srv, &[], &[]).await;
}

#[tokio::test]
async fn remove_connected_and_withdraw_waiting() {
    let srv = server!();
    let a = User::new(&srv, "alice").await;
    let b = User::new(&srv, "bob").await;
    let c = User::new(&srv, "carol").await;

    a.add_ok(&srv, "bob").await;
    b.add_ok(&srv, "alice").await;
    assert!(connected(&srv, &a, &b).await);

    // Removing a connected contact removes it on both sides.
    assert_eq!(a.remove(&srv, "bob").await.status, StatusCode::NO_CONTENT);
    a.assert_list(&srv, &[], &[]).await;
    b.assert_list(&srv, &[], &[]).await;
    assert!(!connected(&srv, &a, &b).await);
    // A new add starts over as waiting.
    assert_eq!(b.add_ok(&srv, "alice").await.state, ContactState::Waiting);

    // Withdrawing a waiting add.
    a.add_ok(&srv, "carol").await;
    a.assert_list(&srv, &[], &["carol"]).await;
    assert_eq!(a.remove(&srv, "carol").await.status, StatusCode::NO_CONTENT);
    a.assert_list(&srv, &[], &[]).await;
    assert_eq!(c.add_ok(&srv, "alice").await.state, ContactState::Waiting);
    assert!(!connected(&srv, &a, &c).await);

    // Removing someone you never added (or who does not exist) is a quiet no-op, and
    // cannot remove another person's add of you.
    assert_eq!(
        a.remove(&srv, "nobody").await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(a.remove(&srv, "bob").await.status, StatusCode::NO_CONTENT);
    b.assert_list(&srv, &[], &["alice"]).await;
}

#[tokio::test]
async fn concurrent_mutual_adds_connect() {
    let srv = server!();
    for round in 0..5 {
        let (na, nb): (&'static str, &'static str) = match round {
            0 => ("ann0", "ben0"),
            1 => ("ann1", "ben1"),
            2 => ("ann2", "ben2"),
            3 => ("ann3", "ben3"),
            _ => ("ann4", "ben4"),
        };
        let a = User::new(&srv, na).await;
        let b = User::new(&srv, nb).await;
        let (ra, rb) = tokio::join!(a.add(&srv, nb), b.add(&srv, na));
        let states = [
            ra.ok::<AddContactResponse>().state,
            rb.ok::<AddContactResponse>().state,
        ];
        // Serialised by the pair lock: one is waiting, the other completes the pair.
        assert!(states.contains(&ContactState::Connected), "{states:?}");
        assert!(connected(&srv, &a, &b).await);
    }
}

#[tokio::test]
async fn add_before_registration_binds_to_the_new_owner() {
    let srv = server!();
    let a = User::new(&srv, "alice").await;
    a.add_ok(&srv, "late").await;
    let l = User::new(&srv, "late").await;
    l.assert_list(&srv, &[], &[]).await;
    let r = l.add_ok(&srv, "alice").await;
    assert_eq!(r.state, ContactState::Connected);
    a.assert_list(&srv, &["late"], &[]).await;
}

#[tokio::test]
async fn contact_add_is_rate_limited() {
    let srv = server!(|c: &mut synk_server::config::Config| {
        c.rate_limits.contact_add_hour = Limit::per_hour(3);
        c.rate_limits.contact_add_day = Limit::per_day(5);
    });
    let mut a = User::new(&srv, "alice").await;
    for i in 0..3 {
        a.add_ok(&srv, &format!("name{i}")).await;
    }
    let e = a
        .add(&srv, "name3")
        .await
        .assert_err(StatusCode::TOO_MANY_REQUESTS, ApiErrorCode::RateLimited);
    assert!(e.retry_after_secs.is_some());
    // Another device is not affected.
    let b = User::new(&srv, "bob").await;
    b.add_ok(&srv, "name0").await;
    // Next hour: two more, then the daily limit.
    srv.clock.advance(3600);
    a.add_ok(&srv, "name3").await;
    a.add_ok(&srv, "name4").await;
    a.add(&srv, "name5")
        .await
        .assert_err(StatusCode::TOO_MANY_REQUESTS, ApiErrorCode::RateLimited);
    srv.clock.advance(DAY);
    a.reg = a.dev.login(&srv).await.ok();
    a.add_ok(&srv, "name5").await;
}

#[tokio::test]
async fn contact_add_is_rate_limited_per_ip() {
    let srv = server!(|c: &mut synk_server::config::Config| {
        c.rate_limits.contact_add_ip = Limit::per_hour(4);
    });
    let a = User::new(&srv, "alice").await;
    let b = User::new(&srv, "bob").await;
    for i in 0..2 {
        a.add_ok(&srv, &format!("name{i}")).await;
        b.add_ok(&srv, &format!("name{i}")).await;
    }
    b.add(&srv, "name9")
        .await
        .assert_err(StatusCode::TOO_MANY_REQUESTS, ApiErrorCode::RateLimited);
}

#[tokio::test]
async fn released_device_no_longer_grants_access() {
    // Long-lived invites, so the release (not expiry) is what kills Bob's invite.
    let srv = server!(|c: &mut synk_server::config::Config| c.invite_ttl_secs = 200 * DAY);
    let mut a = User::new(&srv, "alice").await;
    let b = User::new(&srv, "bob").await;
    let mut c = User::new(&srv, "carol").await;
    a.add_ok(&srv, "bob").await;
    b.add_ok(&srv, "alice").await;
    c.add_ok(&srv, "bob").await;
    let b_id = b.id(&srv).await;
    let bob_invite = b.invite(&srv).await;
    assert!(connected(&srv, &a, &b).await);

    // Alice and Carol keep logging in; Bob does not.
    srv.clock.advance(89 * DAY);
    a.dev.login(&srv).await.ok::<SessionResponse>();
    c.dev.login(&srv).await.ok::<SessionResponse>();
    srv.clock.advance(2 * DAY);
    assert_eq!(jobs::run_once(&srv.state).await.expect("job").released, 1);
    a.reg = a.dev.login(&srv).await.ok();
    c.reg = c.dev.login(&srv).await.ok();

    // Bob is gone from every list and query.
    a.assert_list(&srv, &[], &[]).await;
    c.assert_list(&srv, &[], &[]).await;
    let a_id = a.id(&srv).await;
    assert!(
        !contacts::are_connected(&srv.state.db, a_id, b_id)
            .await
            .expect("query")
    );
    assert!(
        contacts::connected_contacts_of(&srv.state.db, b_id)
            .await
            .expect("query")
            .is_empty()
    );
    // Bob's invite is dead.
    let a2 = a;
    a2.preview(&srv, &bob_invite.token)
        .await
        .assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
    a2.accept(&srv, &bob_invite.token)
        .await
        .assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
    let cancelled: Option<i64> =
        sqlx::query_scalar("SELECT cancelled_at FROM invites WHERE owner_device = $1")
            .bind(b_id)
            .fetch_one(&srv.state.db)
            .await
            .expect("row");
    assert!(cancelled.is_some());

    // A new owner of the username is a stranger: not connected, and their add starts
    // over as waiting.
    let new_bob = User::new(&srv, "bob").await;
    new_bob.assert_list(&srv, &[], &[]).await;
    assert_eq!(
        new_bob.add_ok(&srv, "alice").await.state,
        ContactState::Waiting
    );
    a2.assert_list(&srv, &[], &[]).await;
    assert!(!connected(&srv, &a2, &new_bob).await);
}
