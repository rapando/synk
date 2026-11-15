//! Account approval (PROTOCOL §8.2 "Account approval"): a pending, rejected, or
//! disabled account gets a session but nothing else beyond `GET /v1/me`, login,
//! rotation, its event stream, and removing its push token; it is invisible to adds,
//! presence, invites, and the relay; approval reaches its event stream; disabling
//! revokes sessions and relay connections.

use reqwest::StatusCode;
use synk_proto::api::{
    AccountStatus, AddContactResponse, ApiErrorCode, ContactState, CreateHoldRequest, MeResponse,
    PROTOCOL_HEADER, PushPlatform, PushTokenRequest, ServerEvent, SessionResponse, event_close,
    paths,
};
use synk_proto::ids::SessionToken;
use synk_server::db::admin::{self, StatusChange};
use synk_server::relay::DENY_NOT_APPROVED;

use crate::contacts::User;
use crate::live::{self, EventClient, TestRelay, wait_denied, wait_for, wait_online};
use crate::presence::{addr_of, get as presence_get, put as presence_put};
use crate::server;
use crate::support::{Resp, TestServer};

/// Approval on, relay settings for live tests.
fn approval(c: &mut synk_server::config::Config) {
    live::tls_relay(c);
    c.require_approval = true;
}

/// What the dashboard does: compare-and-set, then the event hooks.
pub async fn change(srv: &TestServer, user: &User, from: AccountStatus, to: AccountStatus) {
    let id = user.id(srv).await;
    let r = admin::set_status(&srv.state.db, id, from, to, srv.state.now())
        .await
        .expect("status change");
    assert!(
        matches!(r, StatusChange::Changed { .. }),
        "{from:?} -> {to:?}"
    );
    synk_server::events::account_status_changed(&srv.state, id, to);
}

pub async fn me(srv: &TestServer, session: &SessionToken) -> MeResponse {
    srv.get(paths::ME, session).await.ok()
}

async fn put_json<B: serde::Serialize>(
    srv: &TestServer,
    path: &str,
    body: &B,
    session: &SessionToken,
) -> Resp {
    let req = srv
        .http
        .put(format!("{}{path}", srv.base))
        .header(PROTOCOL_HEADER, "1")
        .bearer_auth(session.to_base64())
        .json(body);
    Resp::from(req.send().await.expect("request")).await
}

fn not_approved(r: &Resp, what: &str) {
    assert_eq!(
        (r.status, r.err().code),
        (StatusCode::FORBIDDEN, ApiErrorCode::NotApproved),
        "{what}"
    );
}

/// Every endpoint an account that is not approved may not use answers 403
/// `not_approved`.
async fn assert_restricted(srv: &TestServer, user: &User, approved_peer: &User) {
    let s = user.s();
    let key = approved_peer.dev.device_key().to_base64();
    let hold_id = "AAAAAAAAAAAAAAAAAAAAAA";
    not_approved(&srv.get(paths::CONTACTS, s).await, "list contacts");
    not_approved(&user.add(srv, approved_peer.name).await, "add contact");
    not_approved(
        &user.remove(srv, approved_peer.name).await,
        "remove contact",
    );
    not_approved(&srv.get(paths::INVITES, s).await, "list invites");
    not_approved(
        &srv.post::<()>(paths::INVITES, None, Some(s)).await,
        "create invite",
    );
    not_approved(
        &srv.delete(&paths::INVITE.replace("{invite_id}", hold_id), s)
            .await,
        "cancel invite",
    );
    let invite = approved_peer.invite(srv).await;
    not_approved(&user.preview(srv, &invite.token).await, "preview invite");
    not_approved(&user.accept(srv, &invite.token).await, "accept invite");
    not_approved(
        &presence_put(srv, Some(user), &addr_of(user, "192.0.2.9:4433")).await,
        "publish presence",
    );
    let path = paths::CONTACT_PRESENCE.replace("{device_key}", &key);
    not_approved(&srv.get(&path, s).await, "presence look-up");
    not_approved(
        &srv.get(&format!("{}?role=receiver", paths::HOLDS), s).await,
        "list holds",
    );
    let create = CreateHoldRequest {
        receiver_device_key: approved_peer.dev.device_key(),
        size: 10,
        leaf_log2: 16,
        header_len: 100,
    };
    not_approved(
        &srv.post(paths::HOLDS, Some(&create), Some(s)).await,
        "create hold",
    );
    not_approved(
        &srv.get(&paths::HOLD.replace("{hold_id}", hold_id), s).await,
        "hold status",
    );
    not_approved(
        &put_json(
            srv,
            paths::PUSH_TOKEN,
            &PushTokenRequest {
                platform: PushPlatform::AndroidFcm,
                token: "fcm-token".into(),
            },
            s,
        )
        .await,
        "store push token",
    );
}

#[tokio::test]
async fn pending_account_gets_a_session_and_nothing_else() {
    let srv = server!(approval);
    let a = User::new(&srv, "apalice").await;
    change(&srv, &a, AccountStatus::Pending, AccountStatus::Approved).await;
    let p = User::new(&srv, "appending").await;
    assert_eq!(
        me(&srv, p.s()).await,
        MeResponse {
            username: p.reg.username.clone(),
            status: AccountStatus::Pending
        }
    );
    assert_eq!(me(&srv, a.s()).await.status, AccountStatus::Approved);
    assert_restricted(&srv, &p, &a).await;

    // Allowed: login, `/v1/me`, rotation, the event stream, removing the push token.
    let again: SessionResponse = p.dev.login(&srv).await.ok();
    assert_eq!(
        me(&srv, &again.session).await.status,
        AccountStatus::Pending
    );
    let r = srv
        .post::<()>(paths::CERT_CHALLENGE, None, Some(p.s()))
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(
        srv.delete(paths::PUSH_TOKEN, p.s()).await.status,
        StatusCode::NO_CONTENT
    );
    let (_events, first) = EventClient::connect_ok(&srv, p.s()).await;
    assert_eq!(first, ServerEvent::PresenceSnapshot { contacts: vec![] });

    // Rejected and disabled accounts are held to the same rules.
    change(&srv, &p, AccountStatus::Pending, AccountStatus::Rejected).await;
    assert_eq!(
        me(&srv, &again.session).await.status,
        AccountStatus::Rejected
    );
    let p = crate::contacts::User {
        dev: p.dev,
        reg: again,
        name: p.name,
    };
    assert_restricted(&srv, &p, &a).await;
    change(&srv, &a, AccountStatus::Approved, AccountStatus::Disabled).await;
    let a_again: SessionResponse = a.dev.login(&srv).await.ok();
    let a = crate::contacts::User {
        dev: a.dev,
        reg: a_again,
        name: a.name,
    };
    assert_eq!(me(&srv, a.s()).await.status, AccountStatus::Disabled);
    let b = User::new(&srv, "apbob").await;
    change(&srv, &b, AccountStatus::Pending, AccountStatus::Approved).await;
    assert_restricted(&srv, &a, &b).await;

    // Without a session, `/v1/me` is 401 like everything else.
    let r = srv
        .http
        .get(format!("{}{}", srv.base, paths::ME))
        .header(PROTOCOL_HEADER, "1")
        .send()
        .await
        .expect("request");
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn without_required_approval_accounts_start_approved() {
    let srv = server!(|c| c.require_approval = false);
    let a = User::new(&srv, "freealice").await;
    assert_eq!(me(&srv, a.s()).await.status, AccountStatus::Approved);
    let (by,): (Option<String>,) =
        sqlx::query_as("SELECT status_changed_by FROM devices WHERE username = 'freealice'")
            .fetch_one(&srv.state.db)
            .await
            .expect("query");
    assert_eq!(by.as_deref(), Some("auto"));
}

#[tokio::test]
async fn pending_accounts_are_invisible_to_adds_and_invites() {
    let srv = server!(approval);
    let a = User::new(&srv, "invalice").await;
    change(&srv, &a, AccountStatus::Pending, AccountStatus::Approved).await;
    let p = User::new(&srv, "invpending").await;

    // Adding a pending account looks exactly like adding a name nobody has.
    let to_pending: AddContactResponse = a.add_ok(&srv, "invpending").await;
    let to_nobody: AddContactResponse = a.add_ok(&srv, "invnobody").await;
    assert_eq!(to_pending, to_nobody);
    assert_eq!(to_pending.state, ContactState::Waiting);
    a.assert_list(&srv, &[], &["invnobody", "invpending"]).await;

    // It cannot use invites.
    let invite = a.invite(&srv).await;
    not_approved(&p.preview(&srv, &invite.token).await, "preview");

    // Once approved, its add completes the pair the other side started.
    change(&srv, &p, AccountStatus::Pending, AccountStatus::Approved).await;
    let back = p.add_ok(&srv, "invalice").await;
    assert_eq!(back.state, ContactState::Connected);
    a.assert_list(&srv, &["invpending"], &["invnobody"]).await;

    // An invite it created while approved is not found by anyone once it is disabled.
    let open = p.invite(&srv).await;
    change(&srv, &p, AccountStatus::Approved, AccountStatus::Disabled).await;
    let c = User::new(&srv, "invcarol").await;
    change(&srv, &c, AccountStatus::Pending, AccountStatus::Approved).await;
    c.preview(&srv, &open.token)
        .await
        .assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
}

#[tokio::test]
async fn relay_refuses_accounts_that_are_not_approved() {
    let srv = server!(approval);
    let relay = TestRelay::start(&srv).await;
    let p = User::new(&srv, "relpending").await;
    let p_id = p.id(&srv).await;
    let ep = relay.endpoint(p.dev.transport_seed()).await;
    assert_eq!(wait_denied(&ep).await, DENY_NOT_APPROVED);
    assert_eq!(srv.state.relay.connections_of(p_id), 0);
    ep.close().await;

    change(&srv, &p, AccountStatus::Pending, AccountStatus::Approved).await;
    let ep = relay.endpoint(p.dev.transport_seed()).await;
    wait_online(&ep).await;
    wait_for("the approved device on the relay", || {
        srv.state.relay.connections_of(p_id) == 1
    })
    .await;

    // Disabling closes the live connection; the next attempt is refused.
    change(&srv, &p, AccountStatus::Approved, AccountStatus::Disabled).await;
    wait_for("the disabled device off the relay", || {
        srv.state.relay.connections_of(p_id) == 0
    })
    .await;
    ep.close().await;
    let ep = relay.endpoint(p.dev.transport_seed()).await;
    assert_eq!(wait_denied(&ep).await, DENY_NOT_APPROVED);
}

#[tokio::test]
async fn approval_reaches_the_pending_device_event_stream() {
    let srv = server!(approval);
    let p = User::new(&srv, "evpending").await;
    let (mut events, _) = EventClient::connect_ok(&srv, p.s()).await;
    change(&srv, &p, AccountStatus::Pending, AccountStatus::Approved).await;
    assert_eq!(
        events.event().await,
        ServerEvent::AccountStatus {
            status: AccountStatus::Approved
        }
    );
    // The same session now works.
    assert_eq!(srv.get(paths::CONTACTS, p.s()).await.status, StatusCode::OK);
}

#[tokio::test]
async fn disabling_revokes_sessions_and_hides_presence() {
    let srv = server!(approval);
    let relay = TestRelay::start(&srv).await;
    let a = User::new(&srv, "disalice").await;
    let b = User::new(&srv, "disbob").await;
    change(&srv, &a, AccountStatus::Pending, AccountStatus::Approved).await;
    change(&srv, &b, AccountStatus::Pending, AccountStatus::Approved).await;
    a.add_ok(&srv, "disbob").await;
    b.add_ok(&srv, "disalice").await;
    let ep = relay.endpoint(a.dev.transport_seed()).await;
    wait_online(&ep).await;
    assert_eq!(
        presence_put(&srv, Some(&a), &addr_of(&a, "192.0.2.7:4433"))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    let seen = presence_get(&srv, &b, &a.dev.device_key()).await;
    assert_eq!(seen.status, StatusCode::OK);

    let (mut a_events, _) = EventClient::connect_ok(&srv, a.s()).await;
    change(&srv, &a, AccountStatus::Approved, AccountStatus::Disabled).await;
    assert_eq!(
        a_events.event().await,
        ServerEvent::AccountStatus {
            status: AccountStatus::Disabled
        }
    );
    assert_eq!(a_events.closed().await, Some(event_close::SESSION_ENDED));
    srv.get(paths::CONTACTS, a.s())
        .await
        .assert_err(StatusCode::UNAUTHORIZED, ApiErrorCode::Unauthorized);
    let a_id = a.id(&srv).await;
    wait_for("relay connection closed", || {
        srv.state.relay.connections_of(a_id) == 0
    })
    .await;

    // Invisible in presence: same 404 as a stranger, and left out of snapshots.
    presence_get(&srv, &b, &a.dev.device_key())
        .await
        .assert_err(StatusCode::NOT_FOUND, ApiErrorCode::NotFound);
    let (_b_events, first) = EventClient::connect_ok(&srv, b.s()).await;
    assert_eq!(first, ServerEvent::PresenceSnapshot { contacts: vec![] });

    // It can still log in to learn its status, and enabling restores it.
    let again: SessionResponse = a.dev.login(&srv).await.ok();
    assert_eq!(
        me(&srv, &again.session).await.status,
        AccountStatus::Disabled
    );
    change(&srv, &a, AccountStatus::Disabled, AccountStatus::Approved).await;
    assert_eq!(
        srv.get(paths::CONTACTS, &again.session).await.status,
        StatusCode::OK
    );
}
