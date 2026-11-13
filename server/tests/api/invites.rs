//! Invites: create/preview/accept, single use, expiry, cancel, ownership, concurrency,
//! hashing at rest, rate limits.

use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use reqwest::StatusCode;
use synk_proto::FromBase64;
use synk_proto::api::{AcceptInviteResponse, ApiErrorCode, ContactState, InvitePreview, paths};
use synk_proto::ids::InviteToken;
use synk_server::config::Config;
use synk_server::rate_limit::Limit;

use crate::contacts::{User, connected};
use crate::server;

const DAY: i64 = 86_400;

fn cancel_path(id: &synk_proto::ids::InviteId) -> String {
    paths::INVITE.replace("{invite_id}", &id.to_base64())
}

#[tokio::test]
async fn invite_happy_path() {
    let srv = server!();
    let a = User::new(&srv, "alice").await;
    let b = User::new(&srv, "bob").await;

    let inv = a.invite(&srv).await;
    let text = inv.token.to_base64();
    assert_eq!(text.len(), 43, "256-bit token");
    assert_eq!(inv.app_link, format!("synk://i/{text}"));
    assert_eq!(inv.link, None, "no public domain configured");
    assert_eq!(
        inv.expires_at - srv.state.now(),
        srv.state.config.invite_ttl_secs
    );
    assert_eq!(srv.state.config.invite_ttl_secs, 7 * DAY);
    let listed = a.invites(&srv).await.invites;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].invite_id, inv.invite_id);
    assert_eq!(listed[0].expires_at, inv.expires_at);
    // The listing never carries the token.
    let raw = srv.get(paths::INVITES, a.s()).await;
    assert!(!String::from_utf8_lossy(&raw.body).contains(&text));

    // Preview shows the owner and consumes nothing (twice).
    for _ in 0..2 {
        let p: InvitePreview = b.preview(&srv, &inv.token).await.ok();
        assert_eq!(p.username.as_str(), "alice");
        assert_eq!(p.device_key, a.dev.device_key());
        assert_eq!(p.cert, a.reg.cert);
    }
    assert_eq!(a.invites(&srv).await.invites.len(), 1);
    assert!(!connected(&srv, &a, &b).await);

    let acc: AcceptInviteResponse = b.accept(&srv, &inv.token).await.ok();
    assert_eq!(acc.contact.username.as_str(), "alice");
    assert_eq!(acc.contact.device_key, a.dev.device_key());
    assert_eq!(acc.contact.cert, a.reg.cert);
    assert!(connected(&srv, &a, &b).await);
    a.assert_list(&srv, &["bob"], &[]).await;
    b.assert_list(&srv, &["alice"], &[]).await;
    let la = a.list(&srv).await;
    assert_eq!(la.contacts[0].device_key, b.dev.device_key());
    assert_eq!(la.contacts[0].cert, b.reg.cert);
    // Used invites are no longer listed.
    assert!(a.invites(&srv).await.invites.is_empty());
    // Adds after an invite connection are idempotent.
    assert_eq!(a.add_ok(&srv, "bob").await.state, ContactState::Connected);
}

#[tokio::test]
async fn link_uses_the_public_domain() {
    let srv = server!(|c: &mut Config| c.public_domain = Some("synk.example".into()));
    let a = User::new(&srv, "alice").await;
    let inv = a.invite(&srv).await;
    assert_eq!(
        inv.link,
        Some(format!("https://synk.example/i/{}", inv.token.to_base64()))
    );
}

#[tokio::test]
async fn invite_accept_completes_a_waiting_add() {
    let srv = server!();
    let a = User::new(&srv, "alice").await;
    let b = User::new(&srv, "bob").await;
    b.add_ok(&srv, "alice").await;
    let inv = a.invite(&srv).await;
    b.accept(&srv, &inv.token)
        .await
        .ok::<AcceptInviteResponse>();
    a.assert_list(&srv, &["bob"], &[]).await;
    b.assert_list(&srv, &["alice"], &[]).await;
}

#[tokio::test]
async fn invite_cannot_be_reused() {
    let srv = server!();
    let a = User::new(&srv, "alice").await;
    let b = User::new(&srv, "bob").await;
    let c = User::new(&srv, "carol").await;
    let inv = a.invite(&srv).await;
    b.accept(&srv, &inv.token)
        .await
        .ok::<AcceptInviteResponse>();

    c.accept(&srv, &inv.token)
        .await
        .assert_err(StatusCode::CONFLICT, ApiErrorCode::Conflict);
    c.preview(&srv, &inv.token)
        .await
        .assert_err(StatusCode::CONFLICT, ApiErrorCode::Conflict);
    assert!(!connected(&srv, &a, &c).await);
    a.assert_list(&srv, &["bob"], &[]).await;

    // A retry by the device that used it reports the connection.
    let again: AcceptInviteResponse = b.accept(&srv, &inv.token).await.ok();
    assert_eq!(again.contact.username.as_str(), "alice");

    // Once removed, the used invite does not reconnect them.
    b.remove(&srv, "alice").await;
    b.accept(&srv, &inv.token)
        .await
        .assert_err(StatusCode::CONFLICT, ApiErrorCode::Conflict);
    assert!(!connected(&srv, &a, &b).await);
}

#[tokio::test]
async fn expired_invite_is_refused() {
    let srv = server!();
    let a = User::new(&srv, "alice").await;
    let b = User::new(&srv, "bob").await;
    let inv = a.invite(&srv).await;

    srv.clock.advance(7 * DAY - 1);
    let a = relogin(&srv, a).await;
    let b = relogin(&srv, b).await;
    b.preview(&srv, &inv.token).await.ok::<InvitePreview>();
    assert_eq!(a.invites(&srv).await.invites.len(), 1);

    srv.clock.advance(1);
    b.preview(&srv, &inv.token)
        .await
        .assert_err(StatusCode::GONE, ApiErrorCode::Expired);
    b.accept(&srv, &inv.token)
        .await
        .assert_err(StatusCode::GONE, ApiErrorCode::Expired);
    assert!(a.invites(&srv).await.invites.is_empty());
    assert!(!connected(&srv, &a, &b).await);

    // The cleanup job deletes it 30 days after expiry.
    srv.clock.advance(30 * DAY + 1);
    let r = synk_server::jobs::run_once(&srv.state).await.expect("job");
    assert_eq!(r.invites_deleted, 1);
}

async fn relogin(srv: &crate::support::TestServer, mut u: User) -> User {
    u.reg = u.dev.login(srv).await.ok();
    u
}

#[tokio::test]
async fn cancelled_invite_is_refused() {
    let srv = server!();
    let a = User::new(&srv, "alice").await;
    let b = User::new(&srv, "bob").await;
    let inv = a.invite(&srv).await;
    let keep = a.invite(&srv).await;

    let path = cancel_path(&inv.invite_id);
    assert_eq!(
        srv.delete(&path, a.s()).await.status,
        StatusCode::NO_CONTENT
    );
    // Idempotent.
    assert_eq!(
        srv.delete(&path, a.s()).await.status,
        StatusCode::NO_CONTENT
    );
    b.preview(&srv, &inv.token)
        .await
        .assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
    b.accept(&srv, &inv.token)
        .await
        .assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
    let open = a.invites(&srv).await.invites;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].invite_id, keep.invite_id);

    // A used invite cannot be cancelled.
    b.accept(&srv, &keep.token)
        .await
        .ok::<AcceptInviteResponse>();
    srv.delete(&cancel_path(&keep.invite_id), a.s())
        .await
        .assert_err(StatusCode::CONFLICT, ApiErrorCode::Conflict);
}

#[tokio::test]
async fn others_cannot_cancel_or_list_my_invites() {
    let srv = server!();
    let a = User::new(&srv, "alice").await;
    let b = User::new(&srv, "bob").await;
    let inv = a.invite(&srv).await;

    srv.delete(&cancel_path(&inv.invite_id), b.s())
        .await
        .assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
    assert!(b.invites(&srv).await.invites.is_empty());
    srv.delete("/v1/invites/not-an-id", b.s())
        .await
        .assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
    // Unauthenticated: no.
    let r = srv
        .http
        .get(format!("{}{}", srv.base, paths::INVITES))
        .header(synk_proto::api::PROTOCOL_HEADER, "1")
        .send()
        .await
        .expect("request");
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    // Still valid for its owner's contact.
    assert_eq!(a.invites(&srv).await.invites.len(), 1);
    b.accept(&srv, &inv.token)
        .await
        .ok::<AcceptInviteResponse>();
}

#[tokio::test]
async fn owner_cannot_accept_own_invite() {
    let srv = server!();
    let a = User::new(&srv, "alice").await;
    let inv = a.invite(&srv).await;
    a.accept(&srv, &inv.token)
        .await
        .assert_err(StatusCode::BAD_REQUEST, ApiErrorCode::BadRequest);
    assert_eq!(a.invites(&srv).await.invites.len(), 1);
    a.assert_list(&srv, &[], &[]).await;
}

#[tokio::test]
async fn unknown_token_is_not_found() {
    let srv = server!();
    let b = User::new(&srv, "bob").await;
    let token = InviteToken(synk_server::crypto::random().expect("rng"));
    b.preview(&srv, &token)
        .await
        .assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
    b.accept(&srv, &token)
        .await
        .assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
}

#[tokio::test]
async fn accept_when_already_connected_consumes_nothing() {
    let srv = server!();
    let a = User::new(&srv, "alice").await;
    let b = User::new(&srv, "bob").await;
    let c = User::new(&srv, "carol").await;
    a.add_ok(&srv, "bob").await;
    b.add_ok(&srv, "alice").await;
    let inv = a.invite(&srv).await;
    let r: AcceptInviteResponse = b.accept(&srv, &inv.token).await.ok();
    assert_eq!(r.contact.username.as_str(), "alice");
    // Still open, and usable by someone else.
    assert_eq!(a.invites(&srv).await.invites.len(), 1);
    c.accept(&srv, &inv.token)
        .await
        .ok::<AcceptInviteResponse>();
    a.assert_list(&srv, &["bob", "carol"], &[]).await;
}

#[tokio::test]
async fn concurrent_accept_has_one_winner() {
    let srv = server!();
    let a = User::new(&srv, "alice").await;
    let names = ["bob", "carol", "dave", "erin", "frank", "grace"];
    let mut users = Vec::new();
    for n in names {
        users.push(User::new(&srv, n).await);
    }
    let inv = a.invite(&srv).await;
    // All accepts in flight at once, each on its own task.
    let mut set = tokio::task::JoinSet::new();
    for (i, u) in users.iter().enumerate() {
        let req = srv
            .http
            .post(format!("{}{}", srv.base, paths::INVITE_ACCEPT))
            .header(synk_proto::api::PROTOCOL_HEADER, "1")
            .bearer_auth(u.s().to_base64())
            .json(&synk_proto::api::InviteTokenRequest { token: inv.token });
        set.spawn(async move { (i, req.send().await.expect("request").status()) });
    }
    let mut wins = Vec::new();
    while let Some(r) = set.join_next().await {
        let (i, status) = r.expect("task");
        if status.is_success() {
            wins.push(i);
        } else {
            assert_eq!(status, StatusCode::CONFLICT);
        }
    }
    assert_eq!(wins.len(), 1, "exactly one accept wins");
    let winner = names[wins[0]];
    a.assert_list(&srv, &[winner], &[]).await;
    for (i, u) in users.iter().enumerate() {
        let expect: &[&str] = if i == wins[0] { &["alice"] } else { &[] };
        u.assert_list(&srv, expect, &[]).await;
    }
    let used_by: Option<i64> = sqlx::query_scalar("SELECT used_by FROM invites")
        .fetch_one(&srv.state.db)
        .await
        .expect("row");
    assert_eq!(used_by, crate::contacts::device_id(&srv, winner).await);
}

#[tokio::test]
async fn token_is_stored_only_as_a_hash() {
    let srv = server!();
    let a = User::new(&srv, "alice").await;
    let inv = a.invite(&srv).await;
    let (id, hash): (Vec<u8>, Vec<u8>) = sqlx::query_as("SELECT id, token_hash FROM invites")
        .fetch_one(&srv.state.db)
        .await
        .expect("row");
    assert_eq!(id, inv.invite_id.as_bytes());
    assert_eq!(
        hash,
        synk_server::db::invites::token_hash(&inv.token).to_vec()
    );
    assert_ne!(hash, inv.token.as_bytes());
    // No column of the row holds the token in any common encoding.
    let row: String = sqlx::query_scalar("SELECT row_to_json(i)::text FROM invites i")
        .fetch_one(&srv.state.db)
        .await
        .expect("row");
    let token = inv.token.as_bytes();
    for needle in [
        HEXLOWER.encode(token),
        BASE64URL_NOPAD.encode(token),
        data_encoding::BASE64.encode(token),
    ] {
        assert!(!row.contains(&needle), "token found in row: {row}");
    }
    assert_eq!(
        InviteToken::from_base64(&inv.token.to_base64()),
        Ok(inv.token)
    );
}

#[tokio::test]
async fn invite_use_is_rate_limited() {
    let srv = server!(|c: &mut Config| {
        c.rate_limits.invite_use_device = Limit::per_minute(3);
        c.rate_limits.invite_use_ip = Limit::per_hour(5);
    });
    let a = User::new(&srv, "alice").await;
    let b = User::new(&srv, "bob").await;
    let c = User::new(&srv, "carol").await;
    let inv = a.invite(&srv).await;
    for _ in 0..3 {
        b.preview(&srv, &inv.token).await.ok::<InvitePreview>();
    }
    // Preview and accept share the per-device limit.
    b.accept(&srv, &inv.token)
        .await
        .assert_err(StatusCode::TOO_MANY_REQUESTS, ApiErrorCode::RateLimited);
    // Another device from the same IP: one more (Bob's refused accept still counted
    // against the IP), then the per-IP limit.
    c.preview(&srv, &inv.token).await.ok::<InvitePreview>();
    c.accept(&srv, &inv.token)
        .await
        .assert_err(StatusCode::TOO_MANY_REQUESTS, ApiErrorCode::RateLimited);
    srv.clock.advance(3600);
    let b = relogin(&srv, b).await;
    b.accept(&srv, &inv.token)
        .await
        .ok::<AcceptInviteResponse>();
}

#[tokio::test]
async fn invite_create_is_rate_limited() {
    let srv = server!(|c: &mut Config| {
        c.rate_limits.invite_create_device = Limit::per_hour(2);
    });
    let a = User::new(&srv, "alice").await;
    a.invite(&srv).await;
    a.invite(&srv).await;
    srv.post::<()>(paths::INVITES, None, Some(a.s()))
        .await
        .assert_err(StatusCode::TOO_MANY_REQUESTS, ApiErrorCode::RateLimited);
}
